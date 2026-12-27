use super::*;
use crate::plan::scope::pg as scope_pg;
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
    c: u64,
    inner: bool,
    prefix: bool,
) -> Result<String, SiftError> {
    unsafe {
        let pl = &*p;
        let ptr = if inner {
            cat(
                2,
                c,
                0,
                0,
                &[u64::from(pl.leg.rel), u64::from(prefix), 0, 0, 0, 0, 0, 7],
            )?[0]
        } else {
            cat(
                2,
                p2u(pl.root),
                c,
                0,
                &[u64::from(prefix), 0, 0, 0, 0, 0, 0, 8],
            )?[0]
        };
        Ok((crate::guard::cstr_or_empty(u2p::<c_char>(ptr))).to_owned())
    }
}
pub fn pairs_predicate_ok(p: *mut CScopePlan, rest: u64, inner: bool) -> Result<bool, SiftError> {
    let pl = unsafe { &*p };
    let pred = copy_obj(p2u(pl.leg.pred))?;
    let target_varno = if inner {
        1u64
    } else {
        scope_pg::relation(p2u(pl.pairs), 0)?[0]
    };
    let _ = cat(2, pred, 1, 0, &[target_varno, 0, 0, 0, 0, 0, 0, 1])?;
    for i in 0..list_len(rest)? {
        let cl = list_nth(rest, i)?;
        if pred == 0 || scope_pg::expression(list_make1(cl)?, pred, 56)?[0] == 0 {
            let txt = condition_text(p, cl, inner, true)?;
            let msg = cstr_to_pg(&format!("the scope relation has another condition: {txt}"))?;
            refuse_plan(p, msg);
            return Ok(false);
        }
    }
    if pred != 0 && (rest == 0 || scope_pg::expression(pred, rest, 56)?[0] == 0) {
        let ex = scope_pg::expression(pred, 0, 4)?[0];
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
    kv: u64,
    in_agg: bool,
    n: u64,
) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag(n)?;
    if t == 1 {
        let v0 = scope_pg::variable(n, 0)?;
        return Ok(v0[0] as u32 == pairs_relid && v0[2] == 0 && (in_agg || !expr_eq(n, kv)?));
    }
    let next_in_agg = in_agg || matches!(t, 21 | 22 | 23);
    let kids = cat(2, n, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 2])?[0];
    for i in 0..list_len(kids)? {
        if scan_by_key_bad_walk(pairs_relid, kv, next_in_agg, list_nth(kids, i)?)? {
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
                    out[0] = scope_pg::relation(p2u(p.pairs), 0)?[1];
                    out[1] = p2u(p.pairs_query);
                    out[2] = scope_pg::relation(p2u(p.pairs), 3)?[2];
                    out[3] = u64::from(p.spec.key_type)
                        | ((p.leg.key as u16 as u64) << 32)
                        | (u64::from(p.spec.by_key) << 48)
                        | (u64::from(p.outer) << 49)
                        | (u64::from(p.route) << 50);
                }
            }
            101 => {
                let r = cat(5, a, u64::from(c != 0), 0, &[])?;
                out[0] = r[0];
                out[1] = r[1];
            }
            102 => out[0] = index_col(u2p(a), u2p(b))? as i64 as u64,
            103 => {
                let mut dk = 0u8;
                out[0] = scalar_dim(u2p(a), u2p(b), &mut dk)? as i64 as u64;
            }
            104 => out[0] = measure_of(u2p(a), u2p(b))? as i64 as u64,
            105 => {
                let coll_bad = (scope_pg::expression(a, 0, 22)?[0] & 1) != 0
                    && c != 0
                    && scope_pg::expression(c as u32 as u64, 0, 29)?[0] == 0;
                let opf = cat(3, a, 13, 1, &[0x200])?[0] as u32;
                out[0] = u64::from(
                    !coll_bad && opf != 0 && scope_pg::expression(b, u64::from(opf), 23)?[0] == 3,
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
                let vs = scope_pg::expression(b, 0, 52)?[0];
                for i in 0..list_len(vs)? {
                    let v = list_nth(vs, i)?;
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
                    let txt = condition_text(p, b, false, true)?;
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
                let r6 = scope_pg::relation(p2u(p.root), 6)?;
                let tlist = scope_pg::query_fields(r6[0], 0)?[3];
                let gc = r6[2];
                if c == 0 {
                    let mut kv = 0u64;
                    for i in 0..list_len(gc)? {
                        let g = cat(2, list_nth(gc, i)?, tlist, 0, &[0, 0, 0, 0, 0, 0, 0, 5])?[0];
                        if key_var(p, u2p(g))? {
                            kv = g;
                        }
                    }
                    out[0] = kv;
                    if kv != 0 {
                        let ckeys = if !p.key_expr.is_null() && tag(p2u(p.key_expr))? == 2 {
                            cat(5, p2u(p.key_expr), 5, 3, &[])?[0] as u32
                        } else {
                            0
                        };
                        out[1] = u64::from(p.spec.key_array) | (u64::from(ckeys) << 8);
                        out[2] = p2u(p.key_expr);
                        out[3] = u64::from(p.spec.key_type);
                    }
                } else {
                    let upper = scope_pg::relation(p2u(p.root), 7)?[0];
                    let pairs_id = scope_pg::relation(p2u(p.pairs), 0)?[0] as u32;
                    let kv = in_u64[0];
                    let mut bad = false;
                    for i in 0..list_len(gc)? {
                        let g = cat(2, list_nth(gc, i)?, tlist, 0, &[0, 0, 0, 0, 0, 0, 0, 5])?[0];
                        if !key_var(p, u2p(g))? && scan_by_key_bad_walk(pairs_id, kv, true, g)? {
                            bad = true;
                            break;
                        }
                    }
                    if !bad {
                        let o_exprs = scope_pg::plan_fields(scope_pg::relation(b, 5)?[0], 1, 9)?[0];
                        let hv = scope_pg::plan_fields(in_u64[1], 2, 9)?[0];
                        let u_exprs = if upper != 0 {
                            scope_pg::plan_fields(upper, 1, 9)?[0]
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
    let tl = scope_pg::query_fields(p2u(pl.pairs_query), 0)?[3];
    if att < 1 || i32::from(att) > list_len(tl)? {
        return Ok(0);
    }
    let te = list_nth(tl, i32::from(att) - 1)?;
    let ex = scope_pg::node_fields(te, 0, 11)?[0];
    Ok(if tag(ex)? == 1 {
        scope_pg::variable(ex, 0)?[1] as i16
    } else {
        0
    })
}
pub fn pairs_attno(p: *const CScopePlan, v: *const c_void) -> Result<i16, SiftError> {
    let pl = unsafe { &*p };
    let v0 = scope_pg::variable(p2u(v), 0)?;
    let pid = scope_pg::relation(p2u(pl.pairs), 0)?[0];
    if v0[0] == pid && v0[2] == 0 {
        pairs_col(p, v0[1] as i16)
    } else {
        Ok(0)
    }
}
pub fn key_var(p: *const CScopePlan, n: *const c_void) -> Result<bool, SiftError> {
    if n.is_null() || tag(p2u(n))? != 1 {
        return Ok(false);
    }
    Ok(pairs_attno(p, n)? == unsafe { (*p).leg.key })
}
pub fn key_count(p: *const CScopePlan, a: *const c_void) -> Result<bool, SiftError> {
    let ar = scope_pg::node_fields(p2u(a), 0, 17)?;
    if list_len(ar[0])? != 1 {
        return Ok(false);
    }
    let arg = scope_pg::node_fields(list_nth(ar[0], 0)?, 0, 11)?[0];
    if arg == 0 {
        return Ok(false);
    }
    let kr = cat(5, p2u(a), 0, 0, &[])?;
    if kr[0] == 0 || kr[1] != 6 || !key_var(p, u2p(arg))? {
        return Ok(false);
    }
    let ty = expr_type_mod_coll(arg)?.0;
    let coll = (ar[2] >> 32) as u32;
    Ok((scope_pg::expression(u64::from(ty), 0, 22)?[0] & 1) == 0
        || coll == 0
        || scope_pg::expression(u64::from(coll), 0, 29)?[0] != 0)
}
pub fn distinct_count(
    p: *mut CScopePlan,
    a: *const c_void,
    g: *mut CSiftAggCall,
) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&keys_ext);
    let Some((slot, fc, vt, at)) = run_distinct_count(&h, p2u(p), p2u(a))? else {
        return Ok(false);
    };
    unsafe {
        let mut call: CSiftAggCall = MaybeUninit::zeroed().assume_init();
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
            am.push(scope_pg::expression(u64::from(a.arg.typid), 0, 32)?[0] != 0);
        }
        let keys_bound = pl.spec.key_given || pl.spec.key_rel;
        let keys_listed = pl.spec.key_given && pl.spec.key_array;
        Ok(key_count_ok_pure(
            cols,
            &ak,
            &af,
            &am,
            pl.spec.has_dim_usage,
            pl.spec.map_each,
            pl.layout.has_entity_month,
            pl.spec.map_agg_mask,
            pl.spec.by_key,
            keys_bound,
            keys_listed,
            nparts,
        ))
    }
}
pub fn runtime_stable_expr(r: *mut c_void) -> Result<bool, SiftError> {
    let n = p2u(r);
    Ok(scope_pg::expression(n, 0, 6)?[0] == 0
        && scope_pg::expression(n, 0, 7)?[0] == 0
        && scope_pg::expression(n, 0, 8)?[0] == 0
        && scope_pg::expression(n, 0, 30)?[0] == 0)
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
pub fn case_count(a: *const c_void, kind: u32) -> Result<*const c_void, SiftError> {
    let ar = scope_pg::node_fields(p2u(a), 0, 17)?;
    let arg = if list_len(ar[0])? == 1 {
        scope_pg::node_fields(list_nth(ar[0], 0)?, 0, 11)?[0]
    } else {
        0
    };
    if ar[1] != 0 || (kind != 1 && (kind != 2 || ar[2] as u32 != OID_INT8)) {
        return Ok(ptr::null());
    }
    let cr = cat(5, arg, 2, 0, &[u64::from(kind == 2)])?;
    if cr[0] != 0 && tag(cr[1])? == 2 && scope_pg::constant(cr[1], 0)?[0] == 0 {
        Ok(u2p(cr[0]))
    } else {
        Ok(ptr::null())
    }
}
pub fn bin_filter(
    p: *mut CScopePlan,
    n: *const c_void,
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
    out: *const c_void,
    extra: *const sift_abi::PgGroupPathExtra,
    by_key: *mut bool,
    key_var_out: *mut *mut c_void,
) -> Result<bool, SiftError> {
    let h = PgScopeHost::new(&keys_ext);
    let (ok, bk, kv) = run_scan_by_key_ok(&h, p2u(p), p2u(out), p2u(extra))?;
    unsafe {
        *by_key = bk;
        *key_var_out = u2p(kv);
    }
    Ok(ok)
}
pub unsafe extern "C" fn sift_agg_scope_bin_filter(
    p: *mut CScopePlan,
    n: *const c_void,
    meas: *mut c_int,
    mask: *mut c_int,
) -> bool {
    unsafe { scope_pg_call(false, || bin_filter(p, n, meas, mask)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_runtime_stable_expr(r: *mut c_void) -> bool {
    unsafe { scope_pg_call(false, || runtime_stable_expr(r)) }
}
/* ---- Route-match engine (`agg_plan_scope_a.c`) ---- */
pub fn rm_ext(
    legs_ptr: *mut CSiftScopeLeg,
    op: u32,
    a: u64,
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
                    101 => u64::from(is_int_eq_op(a)?),
                    102 => u64::from(plain_rel_rte(a, c, b as u32)?),
                    104 => u64::from(key_clause(a, c, in_i32[0] as i16, &mut k)?),
                    105 => u64::from(
                        (scope_pg::query_fields(a, 2)?[0] & 8) != 0
                            || scope_pg::expression(a, 0, 38)?[0] != 0,
                    ),
                    _ => p2u(sift_agg_scope_match_two_paths(
                        u2p(a),
                        u2p(b),
                        true,
                        &mut why,
                    )),
                };
                out[1] = k;
            }
            103 => {
                let mut all = true;
                for i in 0..list_len(a)? {
                    let cp = copy_obj(list_nth(a, i)?)?;
                    let _ = cat(2, cp, 1, 0, &[c as u64, 0, 0, 0, 0, 0, 0, 1])?;
                    let mut found = false;
                    for j in 0..list_len(b)? {
                        if expr_eq(list_nth(b, j)?, cp)? {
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
                let leg = &*u2p::<CSiftScopeLeg>(a);
                out[0] = u64::from(leg.rel);
                out[1] = (leg.member as u16 as u64) | ((leg.key as u16 as u64) << 16);
                out[2] = p2u(leg.pred);
            }
            108 => {
                let r0 = scope_pg::range_table(a, 0)?[0];
                if (r0 & 0xF) != 6 {
                    out[0] = 0;
                } else {
                    let r2 = scope_pg::range_table(a, 2)?;
                    let jtype = (r2[0] >> 8) as u32;
                    let av = r2[3];
                    if jtype != 0 || c > list_len(av)? {
                        out[0] = 1;
                    } else {
                        out[0] = 2;
                        out[1] = list_nth(av, c - 1)?;
                    }
                }
            }
            109 => {
                let q0 = scope_pg::query_fields(a, 0)?;
                let q1 = scope_pg::query_fields(a, 1)?;
                let q2 = scope_pg::query_fields(a, 2)?;
                let base_ok = (q0[0] & 1) != 0
                    && (q2[0] & 8) == 0
                    && scope_pg::expression(a, 0, 38)?[0] == 0
                    && q1[0] == 0
                    && q0[2] != 0;
                let agg_ok = c == 0 || ((q2[0] & 1) == 0 && q2[1] == 0 && q2[2] == 0 && q1[2] == 0);
                out[0] = u64::from(base_ok && agg_ok);
            }
            110 => {
                let p = &mut *u2p::<CScopePlan>(a);
                let owner = if p.summary.is_null() {
                    p.irel
                } else {
                    p.summary
                };
                let nlegs = cat(5, p2u(owner), 17, 4, &[c as u64, p2u(legs_ptr)])?[0] as i32;
                let rte = if p.pairs.is_null() {
                    0
                } else {
                    rte_fetch(p2u(p.root), scope_pg::relation(p2u(p.pairs), 0)?[0] as u32)?
                };
                let ops = &*p
                    .scope
                    .cast::<crate::plan::abi::scope::CSiftScopeOpsPrefix>();
                if p.route
                    && !p.pairs.is_null()
                    && !p.pairs_raw.is_null()
                    && nlegs > 0
                    && rte != 0
                    && ((scope_pg::range_table(rte, 0)?[0] & 0xF) == 2
                        || cte_query(p.root, rte)? != 0)
                    && cat(5, p2u(owner), 18, 4, &[c as u64])?[0] == 0
                {
                    let lay_ok = if !p.summary.is_null() {
                        ops.derived_layout
                            .is_some_and(|f| f(p.irel, p.summary, &mut p.layout))
                    } else {
                        ops.layout.is_some_and(|f| f(p.irel, c, &mut p.layout))
                    };
                    if lay_ok && fact_attno(p, p.layout.member_col)? == in_i32[0] as i16 {
                        let leg0 = &*legs_ptr;
                        let kt = cat(3, u64::from(leg0.rel), 2, 1, &[leg0.key as u64])?[0] as u32;
                        if is_int_type(kt) && ops.key_codes.is_some_and(|f| f(kt, kt)) {
                            out[0] = 1;
                            out[1] = p2u(p.pairs_raw);
                            out[2] = p2u(legs_ptr);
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
        rm_ext(ptr::null_mut(), op, a, b, c, iu, ii, ib)
    });
    run_any_sublink_lhs(&h, sl)
}
pub fn route_match_query(
    p: *mut CScopePlan,
    ord: i32,
    fact_att: i16,
    pairs_att: i16,
    keys_out: *mut *mut c_void,
) -> Result<bool, SiftError> {
    let mut legs: [CSiftScopeLeg; 2] = unsafe { MaybeUninit::zeroed().assume_init() };
    let legs_ptr = legs.as_mut_ptr();
    let _ext =
        PgScopeHost::bind(|op, a, b, c, iu, ii, ib| rm_ext(legs_ptr, op, a, b, c, iu, ii, ib));
    let h = PgScopeHost::new(&_ext);
    if let Some(k) = run_route_match_query(&h, p2u(p), ord, fact_att, pairs_att)? {
        unsafe { *keys_out = u2p(k) };
        return Ok(true);
    }
    Ok(false)
}
pub fn route_member_matches(
    p: *mut CScopePlan,
    dim: *const c_void,
    fact_att: i16,
    ord_out: &mut i32,
) -> Result<bool, SiftError> {
    unsafe {
        let _ = cat(5, p2u(p), 0, 4, &[])?;
        let n = cat(5, p2u(p), 2, 3, &[])?[0] as i32;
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
                    .is_some_and(|f| f(pl.irel, pl.summary, &mut pl.layout))
            } else {
                ops.layout.is_some_and(|f| f(pl.irel, o, &mut pl.layout))
            };
            if !lay_ok
                || fact_attno(pl, pl.layout.member_col)? != fact_att
                || cat(5, p2u(owner), 18, 4, &[o as u64])?[0] != 0
            {
                continue;
            }
            let mut legs: [CSiftScopeLeg; 2] = MaybeUninit::zeroed().assume_init();
            let nlegs = cat(5, p2u(owner), 17, 4, &[o as u64, p2u(legs.as_mut_ptr())])?[0] as i32;
            let mut has_dim = false;
            if nlegs > 0 && !dim.is_null() && legs[0].rel != 0 {
                let drelids = scope_pg::relation(p2u(dim), 3)?[1];
                let mut r = bms_next(drelids, -1)?;
                while r >= 0 {
                    let rte = rte_fetch(p2u(pl.root), r as u32)?;
                    if (scope_pg::range_table(rte, 0)?[0] & 0xF) == 5
                        && scope_pg::range_table(rte, 1)?[0] as u32 == legs[0].rel
                    {
                        has_dim = true;
                    }
                    r = bms_next(drelids, r)?;
                }
            }
            if !has_dim {
                *ord_out = o;
                ok = true;
                break;
            }
        }
        let _ = cat(5, p2u(p), 1, 4, &[])?;
        Ok(ok)
    }
}
pub fn route_find(
    p: *mut CScopePlan,
    ix: *mut c_void,
    fact_att: i16,
    summary: *mut u32,
    match_fn: unsafe extern "C" fn(*mut CScopePlan, *mut c_void) -> bool,
    arg: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        if !ix.is_null() && cat(5, p2u(p), 1, 3, &[p2u(ix)])?[0] != 0 && match_fn(p, arg) {
            sift_pg_base::guard::write_opt(summary, 0);
            return Ok(true);
        }
        if !summary.is_null() {
            let scope_am = cat(3, 0, 100, 4, &[])?[0] as u32;
            let fact = (*p).fact;
            let ixs = scope_pg::relation(p2u(fact), 4)?[2];
            for i in 0..list_len(ixs)? {
                let cand = list_nth(ixs, i)?;
                let ci = scope_pg::plan_fields(cand, 0, 0)?;
                let nkey = ((ci[2] >> 8) & 0xFFFF) as u16 as i16;
                let k0 = if nkey >= 1 {
                    scope_pg::plan_fields(cand, 0, 1)?[0] as i16
                } else {
                    0
                };
                if ci[1] as u32 == scope_am
                    && (nkey < 1 || k0 == 0 || k0 == fact_att)
                    && cat(5, p2u(p), 0, 3, &[p2u(fact), cand])?[0] != 0
                    && (*p).index == ix.cast()
                    && match_fn(p, arg)
                {
                    *summary = ci[0] as u32;
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
pub fn route_members(
    scope: *const c_void,
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut c_void,
    dim: *mut c_void,
    ix: *mut c_void,
    fact_att: i16,
    ords: *mut c_int,
    summaries: *mut u32,
    cap: i32,
) -> Result<i32, SiftError> {
    unsafe {
        let guc = crate::plan::scope::pg_leaf::guc_snapshot()?.0;
        if cap <= 0 || (guc & 1) == 0 {
            return Ok(0);
        }
        let f3 = scope_pg::relation(p2u(fact), 3)?;
        let f_id = scope_pg::relation(p2u(fact), 0)?[0] as u32;
        if (f3[0] & 1) == 0 || !plain_table(rte_fetch(p2u(root), f_id)?)? {
            return Ok(0);
        }
        if !dim.is_null() {
            let d0 = scope_pg::relation(p2u(dim), 0)?;
            let d3 = scope_pg::relation(p2u(dim), 3)?;
            if (d3[0] & 1) != 0
                && d0[1] == 0
                && (scope_pg::range_table(rte_fetch(p2u(root), d0[0] as u32)?, 0)?[0] & 0xF) == 5
            {
                return Ok(0);
            }
        }
        let (mut n, cap_u) = (0usize, cap as usize);
        let mut p: CScopePlan = MaybeUninit::zeroed().assume_init();
        p.scope = scope;
        p.root = root;
        p.fact = fact;
        p.index = ix.cast();
        p.route = true;
        let mut o_val = 0i32;
        if !ix.is_null()
            && cat(5, p2u(&p), 1, 3, &[p2u(ix)])?[0] != 0
            && route_member_matches(&mut p, dim, fact_att, &mut o_val)?
        {
            *ords.add(n) = o_val;
            *summaries.add(n) = 0;
            n += 1;
            if n >= cap_u {
                return Ok(n as i32);
            }
        }
        let scope_am = cat(3, 0, 100, 4, &[])?[0] as u32;
        let ixs = scope_pg::relation(p2u(fact), 4)?[2];
        for i in 0..list_len(ixs)? {
            let cand = list_nth(ixs, i)?;
            let ci = scope_pg::plan_fields(cand, 0, 0)?;
            let nkey = ((ci[2] >> 8) & 0xFFFF) as u16 as i16;
            let k0 = if nkey >= 1 {
                scope_pg::plan_fields(cand, 0, 1)?[0] as i16
            } else {
                0
            };
            let mut cp: CScopePlan = MaybeUninit::zeroed().assume_init();
            cp.scope = scope;
            cp.root = root;
            cp.fact = fact;
            cp.index = ix.cast();
            cp.route = true;
            if ci[1] as u32 == scope_am
                && (nkey < 1 || k0 == 0 || k0 == fact_att)
                && cat(5, p2u(&cp), 0, 3, &[p2u(fact), cand])?[0] != 0
                && cp.index == ix.cast()
                && route_member_matches(&mut cp, dim, fact_att, &mut o_val)?
            {
                *ords.add(n) = o_val;
                *summaries.add(n) = ci[0] as u32;
                n += 1;
                if n >= cap_u {
                    break;
                }
            }
        }
        Ok(n as i32)
    }
}
pub unsafe extern "C" fn sift_agg_scope_route_member(
    scope: *const c_void,
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut c_void,
    dim: *mut c_void,
    ix: *mut c_void,
    fact_att: i16,
    ord: *mut c_int,
    summary: *mut u32,
) -> bool {
    unsafe {
        scope_pg_call(false, || {
            Ok(route_members(scope, root, fact, dim, ix, fact_att, ord, summary, 1)? > 0)
        })
    }
}
