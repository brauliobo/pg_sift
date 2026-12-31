use super::mm_test;
use crate::guard;
use crate::plan::abi::scope::CSiftScopeOpsPrefix;
use crate::plan::abi::scope::{CSiftScopeLeg, ScopePlan, plain_agg_col};
use crate::plan::consts::OID_INT8;
use crate::plan::pb::backend::query::catalog_oids;
use crate::plan::scope::dim_compose::scalar_dim;
use crate::plan::scope::lookup_map::map_each::const_double;
use crate::plan::scope::match_driver::{match_two_paths, open_legs, single_pairs};
use crate::plan::scope::matching::pairs::{cte_query, plain_table};
use crate::plan::scope::matching::{key_clause, plain_rel_rte};
use crate::plan::scope::periods::{is_int_eq_op, is_int_type};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf;
use crate::plan::scope::pg_leaf::{
    PgScopeHost, bms_is_member, copy_obj, cstr_to_pg, expr_eq, expr_type_mod_coll, list_first, list_len, list_make1,
    list_nth, p2u, raw, rte_fetch, tag, u2p,
};
use crate::plan::scope::plan_path::{fact_attno, index_col, measure_of};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftScopeOps;
use sift_abi::{HostIndexOptInfo, HostPlannerInfo, HostRelOptInfo};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CSiftAggCall;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::planning::planning;
use sift_pg_sys::pg::IndexOptInfo;
use sift_vec::scope_plan::keys_engine::KeyCountOkPureArgs;
use sift_vec::scope_plan::keys_engine::{
    key_count_ok_pure, run_bin_filter, run_distinct_count, run_key_filter, run_scan_by_key_ok,
};
use sift_vec::scope_plan::route_engine::run_route_match_query;
/* ---- Keys engine (`agg_plan_scope_b.c`) ---- */
pub fn refuse_plan(plan: &mut ScopePlan<'_>, why: *const c_char) {
    if plan.why.is_null() {
        plan.why = why;
    }
}
pub fn condition_text(
    pl: &ScopePlan<'_>,
    c: *mut sift_abi::PgNode,
    inner: bool,
    prefix: bool,
) -> Result<String, SiftError> {
    unsafe {
        let ptr = if inner {
            cat::deparse(c, u64::from(pl.leg.rel), u64::from(prefix))?
        } else {
            cat::deparse_planning(pl.root.as_ptr().cast(), c, u64::from(prefix))?
        };
        Ok((crate::guard::cstr_or_empty(ptr.cast::<c_char>())).to_owned())
    }
}
pub fn pairs_predicate_ok(pl: &mut ScopePlan<'_>, rest: u64, inner: bool) -> Result<bool, SiftError> {
    let pred = copy_obj((pl.leg.pred) as usize as u64)?;
    let target_varno = if inner { 1u64 } else { scope_pg::relation_base(raw(pl.pairs))?.0 };
    let _ = cat::change_vars(pred, 1, target_varno)?;
    for cl in crate::plan::scope::pg_leaf::list_ptrs(rest) {
        if pred == 0 || nodes::implied(list_make1(cl)?, pred)? == 0 {
            let txt = condition_text(pl, crate::pg::node_ptr(cl), inner, true)?;
            let msg = cstr_to_pg(&format!("the scope relation has another condition: {txt}"))?;
            refuse_plan(pl, msg);
            return Ok(false);
        }
    }
    if pred != 0 && (rest == 0 || nodes::implied(pred, rest)? == 0) {
        let ex = nodes::ands_explicit(pred)?;
        let txt = condition_text(pl, ex, inner, false)?;
        let msg = cstr_to_pg(&format!(
            "the pairs of the scope are the rows of its unique btree that satisfy {txt}: the statement does not state it"
        ))?;
        refuse_plan(pl, msg);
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
        return Ok(v0[0] as u32 == pairs_relid && v0[2] == 0 && (in_agg || !expr_eq(crate::pg::node_ptr(n), kv)?));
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
                let p = &*u2p::<ScopePlan<'_>>(a);
                if c == 0 {
                    out[0] = p.layout.member_col as u64;
                    out[1] = u64::from(p.spec.map_each)
                        | (u64::from(p.leaf.is_some()) << 1)
                        | (u64::from(p.layout.has_dsets) << 2);
                } else {
                    let p_id = scope_pg::relation_base(raw(p.pairs))?.0 as i32;
                    let pairs_2hop = p.lookup_rels().iter().any(|lr| {
                        lr.rel != raw(p.pairs)
                            && scope_pg::relation_shape(lr.rel.cast())
                                .and_then(|s| bms_is_member(p_id, s.1))
                                .unwrap_or(false)
                    });
                    out[0] = scope_pg::relation_base(raw(p.pairs))?.1;
                    out[1] = (p.pairs_query) as usize as u64;
                    out[2] = if pairs_2hop { 0 } else { scope_pg::relation_shape(raw(p.pairs))?.2 };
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
            102 => out[0] = index_col(&*u2p::<ScopePlan<'_>>(a), u2p(b))? as i64 as u64,
            103 => {
                let mut dk = 0u8;
                out[0] = scalar_dim(&*u2p::<ScopePlan<'_>>(a), u2p(b), &mut dk)? as i64 as u64;
            }
            104 => out[0] = measure_of(&mut *u2p::<ScopePlan<'_>>(a), u2p(b))? as i64 as u64,
            105 => {
                let coll_bad =
                    (nodes::type_collatable(a)? & 1) != 0 && c != 0 && nodes::deterministic(c as u32 as u64)? == 0;
                let opf = cat::tail::type_operators(a, 0x200)?.0 as u32;
                out[0] = u64::from(!coll_bad && opf != 0 && nodes::operator_strategy(b, u64::from(opf))? == 3);
            }
            106 => {
                out[0] = u64::from((*u2p::<ScopePlan<'_>>(a)).finds_key(b as u32, c as u32)?);
            }
            107 => out[0] = pairs_attno(&*u2p::<ScopePlan<'_>>(a), u2p(b))? as i64 as u64,
            108 => {
                let p = &*u2p::<ScopePlan<'_>>(a);
                let leg_key = p.leg.key;
                let vs = (nodes::pull_vars(crate::pg::node_ptr(b))?) as usize as u64;
                for v in crate::plan::scope::pg_leaf::list_ptrs(vs) {
                    let att = if c != 0 { scope_pg::variable(v, 0)?[1] as i16 } else { pairs_attno(p, u2p(v))? };
                    if att != leg_key {
                        out[0] = 1;
                        break;
                    }
                }
            }
            109 => out[0] = u64::from(pairs_predicate_ok(&mut *u2p::<ScopePlan<'_>>(a), b, c != 0)?),
            110 => {
                let p = &mut *u2p::<ScopePlan<'_>>(a);
                let msg = match c {
                    1 => c"the scope key is not bound by an equality or an IN list of constants or parameters".as_ptr(),
                    2 => c"the scope key is bound more than once".as_ptr(),
                    3 => {
                        let txt = condition_text(p, crate::pg::node_ptr(b), false, true)?;
                        cstr_to_pg(&format!("the scope relation has another condition: {txt}"))?
                    }
                    _ => c"the sub-select over the scope relation has a condition outside it".as_ptr(),
                };
                refuse_plan(p, msg);
            }
            111 => {
                let p = &mut *u2p::<ScopePlan<'_>>(a);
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
                let p = &*u2p::<ScopePlan<'_>>(a);
                if mm_test(&p.layout.bin_meas.w, c as u32) {
                    out[0] = 1;
                    out[1] = p.layout.bin_cut[c as usize][0].to_bits();
                    out[2] = p.layout.bin_cut[c as usize][1].to_bits();
                }
            }
            114 => {
                let p = &*u2p::<ScopePlan<'_>>(a);
                let r6 = scope_pg::planner_query(p.root.as_ptr().cast())?;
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
                        let ckeys = if !p.key_expr.is_null() && tag((p.key_expr) as usize as u64)? == 2 {
                            crate::plan::fuse::show::scope_const_keys(p.key_expr.cast())? as u32
                        } else {
                            0
                        };
                        out[1] = u64::from(p.spec.key_array) | (u64::from(ckeys) << 8);
                        out[2] = (p.key_expr) as usize as u64;
                        out[3] = u64::from(p.spec.key_type);
                    }
                } else {
                    let upper = scope_pg::upper_targets(p.root.as_ptr().cast())?.0;
                    let pairs_id = scope_pg::relation_base(raw(p.pairs))?.0 as u32;
                    let kv = crate::pg::node_ptr(in_u64[0]);
                    let mut bad = false;
                    for item in crate::plan::scope::pg_leaf::list_ptrs(gc) {
                        let g = cat::sort_expression(item, tlist)?;
                        if !key_var(p, g)? && scan_by_key_bad_walk(pairs_id, kv, true, g as usize as u64)? {
                            bad = true;
                            break;
                        }
                    }
                    if !bad {
                        let o_exprs = nodes::pathtarget_exprs(scope_pg::relation_paths(crate::pg::node_ptr(b))?.0)?;
                        let hv = nodes::grouppathextradata_havingqual(crate::pg::node_ptr(in_u64[1]))?;
                        let u_exprs =
                            if !upper.is_null() { nodes::pathtarget_exprs(upper as usize as u64)? } else { 0 };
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
pub fn pairs_col(pl: &ScopePlan<'_>, att: i16) -> Result<i16, SiftError> {
    if pl.pairs_member_att != 0 {
        return Ok(if att == pl.pairs_member_att { pl.leg.member } else { 0 });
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
    Ok(if tag(ex)? == 1 { scope_pg::variable(ex, 0)?[1] as i16 } else { 0 })
}
pub fn pairs_attno(pl: &ScopePlan<'_>, v: *const sift_abi::PgNode) -> Result<i16, SiftError> {
    let v0 = scope_pg::variable((v.cast_mut()) as usize as u64, 0)?;
    let pid = scope_pg::relation_base(raw(pl.pairs))?.0;
    if v0[0] == pid && v0[2] == 0 { pairs_col(pl, v0[1] as i16) } else { Ok(0) }
}
pub fn key_var(p: &ScopePlan<'_>, n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() || tag((n.cast_mut()) as usize as u64)? != 1 {
        return Ok(false);
    }
    Ok(pairs_attno(p, n)? == p.leg.key)
}
pub fn key_count(p: &ScopePlan<'_>, a: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let ar = nodes::aggref_args_fields(a.cast_mut())?;
    if list_len(ar.0)? != 1 {
        return Ok(false);
    }
    let arg = nodes::target_entry_fields(list_first(ar.0)?)?.0;
    if arg == 0 {
        return Ok(false);
    }
    let kr = cat::tail::aggregate_kind(a.cast_mut())?;
    if kr.0 == 0 || kr.1 != 6 || !key_var(p, u2p(arg))? {
        return Ok(false);
    }
    let ty = expr_type_mod_coll(arg)?.0;
    let coll = (ar.2 >> 32) as u32;
    Ok((nodes::type_collatable(u64::from(ty))? & 1) == 0 || coll == 0 || nodes::deterministic(u64::from(coll))? != 0)
}
pub fn distinct_count(
    p: &mut ScopePlan<'_>,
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
pub fn key_count_ok(pl: &ScopePlan<'_>, nparts: i32) -> Result<bool, SiftError> {
    unsafe {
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
    Ok(nodes::has_vars(n)? == 0 && nodes::volatile(n)? == 0 && nodes::subplans(n)? == 0 && nodes::agg(n)? == 0)
}
pub fn key_bound(p: &mut ScopePlan<'_>) -> Result<bool, SiftError> {
    let given = p.spec.key_given;
    if !given {
        refuse_plan(p, c"the scope key is not bound by an equality or an IN list of constants or parameters".as_ptr());
    }
    Ok(given)
}
pub fn key_filter(p: &mut ScopePlan<'_>) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&keys_ext);
    run_key_filter(&h, p2u(p))
}
pub fn case_count(a: *const sift_abi::PgNode, kind: u32) -> Result<*const sift_abi::PgNode, SiftError> {
    let ar = nodes::aggref_args_fields(a.cast_mut())?;
    let arg = if list_len(ar.0)? == 1 {
        crate::pg::node_ptr(nodes::target_entry_fields(list_first(ar.0)?)?.0)
    } else {
        core::ptr::null_mut()
    };
    if ar.1 != 0 || (kind != 1 && (kind != 2 || ar.2 as u32 != OID_INT8)) {
        return Ok(ptr::null());
    }
    let cr = cat::tail::case_count_predicate(arg, u64::from(kind == 2))?;
    if !cr.0.is_null() && tag((cr.1) as usize as u64)? == 2 && scope_pg::constant((cr.1) as usize as u64, 0)?[0] == 0 {
        Ok(cr.0)
    } else {
        Ok(ptr::null())
    }
}
/// The bins of a measure that a filter keeps.
#[derive(Clone, Copy, Debug)]
pub struct BinFilter {
    pub measure: i32,
    pub bins: i32,
}
pub fn bin_filter(p: &mut ScopePlan<'_>, n: *const sift_abi::PgNode) -> Result<Option<BinFilter>, SiftError> {
    let found = run_bin_filter(&PgScopeHost::new(&keys_ext), p2u(p), p2u(n))?;
    Ok(found.map(|(measure, bins)| BinFilter { measure, bins }))
}
pub fn scan_by_key_ok(
    p: &ScopePlan<'_>,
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
                let mut k = 0u64;
                out[0] = match op {
                    101 => u64::from(is_int_eq_op((a) as usize as u64)?),
                    102 => u64::from(plain_rel_rte(a, c, b as u32)?),
                    104 => u64::from(key_clause((a) as usize as u64, c, in_i32[0] as i16, &mut k)?),
                    105 => u64::from((scope_pg::query_features(a)?.0 & 8) != 0 || nodes::query_reads_rls(a)? != 0),
                    _ => match_two_paths(a, &*u2p(b), true)?.map_or(0, |q| p2u(q)),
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
                        if expr_eq(crate::pg::node_ptr(item), crate::pg::node_ptr(cp))? {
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
                let agg_ok = c == 0 || ((q2.0 & 1) == 0 && q2.1 == 0 && q2.2 == 0 && q1.2.is_null());
                out[0] = u64::from(base_ok && agg_ok);
            }
            110 => {
                let p = &mut *a.cast::<ScopePlan<'_>>();
                let nlegs =
                    crate::plan::host::scope::summary::scope_legs(p.owner().cast(), c as u64, legs_ptr.cast())? as i32;
                let rte = if p.pairs.is_none() {
                    core::ptr::null_mut::<sift_abi::PgNode>()
                } else {
                    (rte_fetch(p.root.as_ptr().cast(), scope_pg::relation_base(raw(p.pairs))?.0 as u32)?).cast()
                };
                if p.route
                    && p.pairs.is_some()
                    && !p.pairs_raw.is_null()
                    && nlegs > 0
                    && !rte.is_null()
                    && ((scope_pg::range_entry(rte.cast())?.0 & 0xF) == 2
                        || !cte_query(p.root.as_ptr().cast(), rte.cast())?.is_null())
                    && single_pairs(p, c)?
                {
                    if p.read_layout(c)? && fact_attno(p, p.layout.member_col)? == in_i32[0] as i16 {
                        let leg0 = &*legs_ptr;
                        let kt = cat::tail::attribute_type(u64::from(leg0.rel), leg0.key as u64)?[0] as u32;
                        if is_int_type(kt) && p.finds_key(kt, kt)? {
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
pub fn route_match_query(
    p: &mut ScopePlan<'_>,
    ord: i32,
    fact_att: i16,
    pairs_att: i16,
    keys_out: *mut *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let mut legs: [CSiftScopeLeg; 2] = sift_pg_base::zero::FromZeros::new_zeroed();
    let legs_ptr = legs.as_mut_ptr();
    let _ext =
        PgScopeHost::bind(|op, a, b, c, iu, ii, ib| rm_ext(legs_ptr, op, crate::pg::node_ptr(a), b, c, iu, ii, ib));
    let h = PgScopeHost::new(&_ext);
    if let Some(k) = run_route_match_query(&h, ptr::from_mut(p) as usize as u64, ord, fact_att, pairs_att)? {
        unsafe { *keys_out = u2p(k) };
        return Ok(true);
    }
    Ok(false)
}
pub fn route_member_matches(
    pl: &mut ScopePlan<'_>,
    dim: *const sift_abi::PgNode,
    fact_att: i16,
) -> Result<Option<c_int>, SiftError> {
    pl.open()?;
    let n = pl.scopes()?;
    let mut found = None;
    for o in 0..n {
        if !pl.read_layout(o)? || fact_attno(pl, pl.layout.member_col)? != fact_att || !single_pairs(pl, o)? {
            continue;
        }
        let (legs, nlegs) = open_legs(pl, o)?;
        let mut has_dim = false;
        if nlegs > 0 && !dim.is_null() && legs[0].rel != 0 {
            let drelids = scope_pg::relation_shape(dim.cast_mut())?.1;
            for r in crate::plan::scope::pg_leaf::bms_members(drelids) {
                let rte = rte_fetch(pl.root.as_ptr().cast(), r as u32)?;
                if (scope_pg::range_entry(rte)?.0 & 0xF) == 5 && scope_pg::range_relation(rte)?.0 as u32 == legs[0].rel
                {
                    has_dim = true;
                }
            }
        }
        if !has_dim {
            found = Some(o);
            break;
        }
    }
    pl.close()?;
    Ok(found)
}
/// Tries the scopes of `index`, or of the table, and then, with `summaries`, those of the summary indexes. Gives
/// what `routed` finds first and the summary that holds it.
pub fn route_find<'p, T>(
    plan: &mut ScopePlan<'p>,
    fact_att: i16,
    summaries: bool,
    mut routed: impl FnMut(&mut ScopePlan<'p>) -> Result<Option<T>, SiftError>,
) -> Result<Option<(T, u32)>, SiftError> {
    let index = plan.index;
    if let Some(index) = index
        && plan.index_usable(index)?
        && let Some(found) = routed(plan)?
    {
        return Ok(Some((found, 0)));
    }
    let candidates = summaries.then(|| plan.fact.indexlist().of::<IndexOptInfo>()).into_iter().flatten();
    for summary in candidates {
        if holds_fact_column(summary, fact_att)
            && plan.take_index(plan.fact, summary)?
            && raw::<_, IndexOptInfo>(plan.index) == raw(index)
            && let Some(found) = routed(plan)?
        {
            return Ok(Some((found, summary.indexoid())));
        }
    }
    Ok(None)
}
/// Whether the summary index reads `fact_att` first, or does not name what it reads.
fn holds_fact_column(summary: PgRef<'_, IndexOptInfo>, fact_att: i16) -> bool {
    let first = summary.key_columns().iter().next().filter(|_| summary.nkeycolumns() > 0);
    u64::from(summary.relam()) == catalog_oids().scope_am && first.is_none_or(|att| att == 0 || att == fact_att.into())
}
/// The first `cap` scopes, each with its summary index or 0, that list the rows of the fact table of `plan` by
/// `fact_att`.
pub fn route_members(
    plan: &ScopePlan<'_>,
    dim: *mut sift_abi::PgNode,
    fact_att: i16,
    cap: usize,
) -> Result<Vec<(c_int, u32)>, SiftError> {
    let (root, fact) = (plan.root.as_ptr().cast(), plan.fact.as_ptr().cast());
    let table = (pg_leaf::guc_snapshot()?.0 & 1) != 0
        && (scope_pg::relation_shape(fact)?.0 & 1) != 0
        && plain_table(rte_fetch(root, plan.fact.relid())?)?;
    if !table {
        return Ok(Vec::new());
    }
    if !dim.is_null() {
        let d0 = scope_pg::relation_base(dim)?;
        let d3 = scope_pg::relation_shape(dim)?;
        if (d3.0 & 1) != 0 && d0.1 == 0 && (scope_pg::range_entry(rte_fetch(root, d0.0 as u32)?)?.0 & 0xF) == 5 {
            return Ok(Vec::new());
        }
    }
    let mut routes = Vec::new();
    let mut fresh = *plan;
    fresh.route = true;
    if let Some(index) = plan.index {
        let mut own = fresh;
        if own.index_usable(index)?
            && let Some(ord) = route_member_matches(&mut own, dim, fact_att)?
        {
            routes.push((ord, 0));
        }
    }
    for summary in plan.fact.indexlist().of::<IndexOptInfo>() {
        if routes.len() >= cap {
            break;
        }
        let mut candidate = fresh;
        if holds_fact_column(summary, fact_att)
            && candidate.take_index(plan.fact, summary)?
            && raw::<_, IndexOptInfo>(candidate.index) == raw(plan.index)
            && let Some(ord) = route_member_matches(&mut candidate, dim, fact_att)?
        {
            routes.push((ord, summary.indexoid()));
        }
    }
    Ok(routes)
}
/// The first scope, with its summary index or 0, that lists the rows of `fact` by `fact_att`.
///
/// # Safety
/// Call in a hook of the planner for `root`, with its relations and an index of `fact`, or null for the table.
pub unsafe fn scope_route_member(
    scope: *const SiftScopeOps,
    root: *mut HostPlannerInfo,
    [fact, dim]: [*mut HostRelOptInfo; 2],
    index: *mut HostIndexOptInfo,
    fact_att: i16,
) -> Result<Option<(c_int, u32)>, SiftError> {
    // SAFETY: as the caller answers; the operations of a store are static.
    unsafe {
        let ops = &*scope.cast::<CSiftScopeOpsPrefix>();
        planning(root.cast(), |query| {
            let Some(fact) = query.given(fact.cast()) else {
                return Ok(None);
            };
            let mut plan = ScopePlan::new(ops, query.root(), fact);
            plan.index = query.given(index.cast());
            Ok(route_members(&plan, dim.cast(), fact_att, 1)?.first().copied())
        })
    }
}
