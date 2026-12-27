#[cfg(feature = "host-pg")]
pub mod pairs;
use crate::plan::abi::scope::{CScopePlan, CSiftScopeLeg};
use crate::plan::scope::dim_compose::pack_special_joins;
use crate::plan::scope::keys_cube::keys::pairs_attno;
use crate::plan::scope::match_driver::sift_agg_scope_match_two_paths;
use crate::plan::scope::periods::cover::reads_rel;
use crate::plan::scope::periods::{is_int_eq_op, is_not_null, is_var_att};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg_leaf::{
    PG_LOCK_ACCESS_SHARE, PG_LOCK_NO_LOCK, bms_add, bms_copy, bms_count, bms_equal, bms_free,
    bms_is_empty, bms_is_member, bms_is_subset, bms_overlap, bms_singleton, bms_singleton_member,
    cat, copy_obj, cstr_to_pg, expr_eq, expr_type_mod_coll, lappend, lappend_int, lcons,
    list_concat, list_copy, list_len, list_make1, list_member_oid, list_nth, list_nth_int, p2u,
    rel_at, rte_fetch, strip_relabel, tag, u2p,
};
use crate::plan::scope::refusals::sift_rs_scope_match_why;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_scope_plan::join_graph::classify_pairs_sjs;
use sift_scope_plan::match_core::{
    classify_arm_roles, key_equality_ok, key_operand_ok, plain_select_flags_ok,
};
#[inline]
pub fn scope_quals(quals: u64) -> Result<u64, SiftError> {
    Ok(if quals == 0 {
        0
    } else {
        scope_pg::expression(quals, 0, 3)?[0]
    })
}
pub fn plain_select(q: u64, allow_sublinks: bool, allow_distinct: bool) -> Result<bool, SiftError> {
    let q0 = scope_pg::query_fields(q, 0)?;
    let q1 = scope_pg::query_fields(q, 1)?;
    let q2 = scope_pg::query_fields(q, 2)?;
    let q3 = scope_pg::query_fields(q, 3)?;
    let mut has_resjunk = false;
    for i in 0..list_len(q0[3])? {
        if scope_pg::node_fields(list_nth(q0[3], i)?, 0, 11)?[2] != 0 {
            has_resjunk = true;
            break;
        }
    }
    Ok(plain_select_flags_ok(
        (q0[0] & 1) != 0,
        has_resjunk,
        (q2[0] & 1) != 0,
        (q2[0] & 2) != 0,
        (q2[0] & 32) != 0,
        allow_sublinks,
        (q2[0] & 4) != 0,
        (q2[0] & 8) != 0,
        q2[1] != 0,
        q1[3] != 0,
        q3[0] != 0,
        q3[1] != 0,
        q1[1] != 0,
        q3[3] != 0,
        q1[2] != 0,
        q2[3] != 0,
        allow_distinct,
        q1[0] != 0,
    ))
}
fn roles_of(q: u64, member_rel: i32, member: i16, key_rel: i32, key: i16) -> Result<u8, SiftError> {
    let tl = scope_pg::query_fields(q, 0)?[3];
    let n = list_len(tl)?;
    let (mut m0, mut k0, mut j0) = (false, false, false);
    let (mut m1, mut k1, mut j1) = (false, false, false);
    if n >= 1 {
        let te = scope_pg::node_fields(list_nth(tl, 0)?, 0, 11)?;
        m0 = is_var_att(te[0], member_rel, member)?;
        k0 = is_var_att(te[0], key_rel, key)?;
        j0 = te[2] != 0;
    }
    if n >= 2 {
        let te = scope_pg::node_fields(list_nth(tl, 1)?, 0, 11)?;
        m1 = is_var_att(te[0], member_rel, member)?;
        k1 = is_var_att(te[0], key_rel, key)?;
        j1 = te[2] != 0;
    }
    Ok(classify_arm_roles(n as usize, m0, k0, j0, m1, k1, j1))
}
pub fn key_clause(c: u64, varno: i32, attno: i16, k_out: &mut u64) -> Result<bool, SiftError> {
    let t = tag(c)?;
    let (array, args, mut opno, collid) = if t == 3 {
        let o = scope_pg::node_fields(c, 0, 1)?;
        (false, o[0], o[1] as u32, (o[3] >> 32) as u32)
    } else if t == 5 {
        let sa = scope_pg::node_fields(c, 0, 15)?;
        if sa[2] == 0 {
            return Ok(false);
        }
        (true, sa[0], sa[1] as u32, sa[3] as u32)
    } else {
        return Ok(false);
    };
    if list_len(args)? != 2 {
        return Ok(false);
    }
    let mut l = strip_relabel(list_nth(args, 0)?)?.1;
    let mut r = strip_relabel(list_nth(args, 1)?)?.1;
    if !array && !is_var_att(l, varno, attno)? && is_var_att(r, varno, attno)? {
        core::mem::swap(&mut l, &mut r);
        opno = scope_pg::expression(u64::from(opno), 0, 20)?[0] as u32;
    }
    if opno == 0 || !is_var_att(l, varno, attno)? {
        return Ok(false);
    }
    let ltype = expr_type_mod_coll(l)?.0;
    let opf = cat(3, u64::from(ltype), 13, 1, &[0x200])?[0] as u32;
    let collatable = (scope_pg::expression(u64::from(ltype), 0, 22)?[0] & 1) != 0;
    let coll_det = collid == 0 || scope_pg::expression(u64::from(collid), 0, 29)?[0] != 0;
    let strat = if opf != 0 {
        scope_pg::expression(u64::from(opno), u64::from(opf), 23)?[0] as i32
    } else {
        0
    };
    if !key_equality_ok(collatable, collid != 0, coll_det, opf != 0, strat) {
        return Ok(false);
    }
    let rty = expr_type_mod_coll(r)?.0;
    let elem_type = if array {
        scope_pg::expression(u64::from(rty), 0, 21)?[0] as u32
    } else {
        rty
    };
    let stable = scope_pg::expression(r, 0, 6)?[0] == 0
        && scope_pg::expression(r, 0, 7)?[0] == 0
        && scope_pg::expression(r, 0, 8)?[0] == 0;
    let is_const = tag(r)? == 2;
    let const_null = is_const && scope_pg::constant(r, 0)?[0] != 0;
    if !key_operand_ok(ltype, elem_type, is_const, const_null, stable) {
        return Ok(false);
    }
    *k_out = r;
    Ok(true)
}
fn join_clause(c: u64, v1: i32, a1: i16, v2: i32, a2: i16) -> Result<bool, SiftError> {
    if tag(c)? != 3 || !is_int_eq_op(c)? {
        return Ok(false);
    }
    let args = scope_pg::node_fields(c, 0, 1)?[0];
    let l = list_nth(args, 0)?;
    let r = list_nth(args, 1)?;
    Ok((is_var_att(l, v1, a1)? && is_var_att(r, v2, a2)?)
        || (is_var_att(l, v2, a2)? && is_var_att(r, v1, a1)?))
}
fn flatten_inner(n: u64, rtis: &mut u64, quals: &mut u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag(n)?;
    if t == 34 {
        let rti = scope_pg::node_fields(n, 0, 14)?[0] as i32;
        *rtis = lappend_int(*rtis, rti)?;
        return Ok(true);
    }
    if t == 33 {
        let f = scope_pg::node_fields(n, 0, 13)?;
        *quals = list_concat(*quals, scope_quals(f[1])?)?;
        for i in 0..list_len(f[0])? {
            if !flatten_inner(list_nth(f[0], i)?, rtis, quals)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if t == 32 {
        let j = scope_pg::node_fields(n, 0, 19)?;
        if (j[0] & 0xFF) != 0 || (j[0] & 256) != 0 {
            return Ok(false);
        }
        *quals = list_concat(*quals, scope_quals(j[3])?)?;
        return Ok(flatten_inner(j[1], rtis, quals)? && flatten_inner(j[2], rtis, quals)?);
    }
    Ok(false)
}
pub fn plain_rel_rte(q: u64, rtindex: i32, expected_rel: u32) -> Result<bool, SiftError> {
    let rtable = scope_pg::query_fields(q, 0)?[1];
    let rte = list_nth(rtable, rtindex - 1)?;
    let r0 = scope_pg::range_table(rte, 0)?;
    let r1 = scope_pg::range_table(rte, 1)?;
    let r2 = scope_pg::range_table(rte, 2)?;
    let relid = r1[0] as u32;
    Ok((r0[0] & 0xF) == 5
        && (r1[1] as u8) == b'r'
        && (expected_rel == 0 || relid == expected_rel)
        && (r2[0] & 2) == 0
        && (r0[0] & 32) == 0
        && !((r2[0] & 1) != 0 && cat(3, u64::from(relid), 10, 1, &[])?[0] != 0)
        && scope_pg::expression(u64::from(relid), 0, 39)?[0] == 0)
}
pub fn only_varno(c: u64, varno: i32) -> Result<bool, SiftError> {
    let v = scope_pg::expression(0, c, 5)?[0];
    let ok = bms_is_member(varno, v)? && bms_count(v)? == 1;
    bms_free(v)?;
    Ok(ok)
}
#[derive(Copy, Clone, Default, Debug)]
struct Cond {
    clause: u64,
    key: u64,
    rest: u64,
}
fn split_conditions(
    quals: u64,
    varno: i32,
    key: i16,
    member: i16,
) -> Result<Option<Cond>, SiftError> {
    let mut out = Cond::default();
    for i in 0..list_len(quals)? {
        let c = list_nth(quals, i)?;
        let mut k = 0u64;
        if key_clause(c, varno, key, &mut k)? {
            if out.key != 0 && expr_eq(c, out.clause)? {
                continue;
            }
            if out.key != 0 {
                return Ok(None);
            }
            out.clause = c;
            out.key = k;
        } else if !is_not_null(c, varno, member)? {
            out.rest = lappend(out.rest, c)?;
        }
    }
    Ok(Some(out))
}
fn arm_text(c: u64, varno: i32, rel: u32) -> Result<String, SiftError> {
    let e = copy_obj(c)?;
    let _ = cat(2, e, varno as u64, 0, &[1, 0, 0, 0, 0, 0, 0, 1])?;
    let p = cat(2, e, u64::from(rel), 0, &[0, 0, 0, 0, 0, 0, 0, 7])?[0];
    Ok(unsafe { crate::guard::cstr_or_empty(u2p::<c_char>(p)) }.to_owned())
}
fn strip_pred_nn(pred: u64, varno: i32, a1: i16, a2: i16) -> Result<u64, SiftError> {
    let mut out = 0u64;
    for i in 0..list_len(pred)? {
        let c = list_nth(pred, i)?;
        if !((a1 != 0 && is_not_null(c, varno, a1)?) || (a2 != 0 && is_not_null(c, varno, a2)?)) {
            out = lappend(out, c)?;
        }
    }
    Ok(out)
}
pub fn pred_exact(
    pred: u64,
    clauses: u64,
    varno: i32,
    nn1: i16,
    nn2: i16,
    mut extra_out: Option<&mut u64>,
    mut missing_out: Option<&mut u64>,
) -> Result<bool, SiftError> {
    let p = strip_pred_nn(copy_obj(pred)?, 1, nn1, nn2)?;
    let _ = cat(2, p, 1, 0, &[varno as u64, 0, 0, 0, 0, 0, 0, 1])?;
    for i in 0..list_len(clauses)? {
        let c = list_nth(clauses, i)?;
        if p == 0 || scope_pg::expression(list_make1(c)?, p, 56)?[0] == 0 {
            if let Some(eo) = extra_out.as_mut() {
                **eo = c;
            }
            return Ok(false);
        }
    }
    if p != 0 && (clauses == 0 || scope_pg::expression(p, clauses, 56)?[0] == 0) {
        if let Some(mo) = missing_out.as_mut() {
            **mo = p;
        }
        return Ok(false);
    }
    Ok(true)
}
fn arm_predicate_why(
    pred: u64,
    rest: u64,
    varno: i32,
    rel: u32,
    nn1: i16,
    nn2: i16,
) -> Result<*const c_char, SiftError> {
    let (mut extra, mut missing) = (0u64, 0u64);
    if pred_exact(
        pred,
        rest,
        varno,
        nn1,
        nn2,
        Some(&mut extra),
        Some(&mut missing),
    )? {
        return Ok(ptr::null());
    }
    let rn_ptr = cat(3, u64::from(rel), 4, 1, &[])?[0];
    let rname = unsafe { crate::guard::cstr_or_empty(u2p::<c_char>(rn_ptr)) };
    let msg = if extra != 0 {
        let at = arm_text(extra, varno, rel)?;
        format!("an arm of the union on {rname}: the scope relation has another condition: {at}")
    } else {
        let ex = scope_pg::expression(missing, 0, 4)?[0];
        let at = arm_text(ex, varno, rel)?;
        format!(
            "an arm of the union on {rname}: the pairs of the scope are the rows of its unique btree that satisfy {at}: the statement does not state it"
        )
    };
    Ok(cstr_to_pg(&msg)?)
}
fn plain_arm(a: u64) -> Result<Option<(u64, u64)>, SiftError> {
    let (mut rtis, mut quals) = (0u64, 0u64);
    if plain_select(a, false, false)?
        && flatten_inner(scope_pg::query_fields(a, 0)?[2], &mut rtis, &mut quals)?
    {
        Ok(Some((rtis, quals)))
    } else {
        Ok(None)
    }
}
fn first_shape(a: u64, rtis: u64, leg: &CSiftScopeLeg) -> Result<bool, SiftError> {
    Ok(list_len(rtis)? == 1 && plain_rel_rte(a, list_nth_int(rtis, 0)?, leg.rel)?)
}
fn second_shape(b: u64, rtis: u64, leg: &CSiftScopeLeg) -> Result<Option<(i32, i32)>, SiftError> {
    if list_len(rtis)? != 2 {
        return Ok(None);
    }
    let (mut g, mut m) = (list_nth_int(rtis, 0)?, list_nth_int(rtis, 1)?);
    if !plain_rel_rte(b, g, leg.rel)? || !plain_rel_rte(b, m, leg.via_rel)? {
        core::mem::swap(&mut g, &mut m);
    }
    if plain_rel_rte(b, g, leg.rel)? && plain_rel_rte(b, m, leg.via_rel)? {
        Ok(Some((g, m)))
    } else {
        Ok(None)
    }
}
fn why_cstr(code: u8) -> *const c_char {
    sift_rs_scope_match_why(code)
}
fn first_path(
    a: u64,
    r: i32,
    quals: u64,
    leg: &CSiftScopeLeg,
    c_out: &mut Cond,
    role_out: &mut u8,
) -> Result<*const c_char, SiftError> {
    *role_out = roles_of(a, r, leg.member, r, leg.key)?;
    if *role_out == 0 {
        return Ok(why_cstr(0));
    }
    let Some(c) = split_conditions(quals, r, leg.key, leg.member)? else {
        return Ok(why_cstr(3));
    };
    *c_out = c;
    arm_predicate_why(p2u(leg.pred), c.rest, r, leg.rel, leg.member, 0)
}
fn second_path(
    b: u64,
    g: i32,
    m: i32,
    quals: u64,
    leg: &CSiftScopeLeg,
    key_out: &mut u64,
    role_out: &mut u8,
) -> Result<*const c_char, SiftError> {
    *role_out = roles_of(b, m, leg.via_member, g, leg.key)?;
    if *role_out == 0 {
        return Ok(why_cstr(0));
    }
    let (mut on_group, mut on_via, mut joined) = (0u64, 0u64, false);
    for i in 0..list_len(quals)? {
        let q = list_nth(quals, i)?;
        if join_clause(q, g, leg.member, m, leg.via_join)? {
            joined = true;
        } else if is_not_null(q, g, leg.member)?
            || is_not_null(q, m, leg.via_join)?
            || is_not_null(q, m, leg.via_member)?
        {
            continue;
        } else if only_varno(q, m)? {
            on_via = lappend(on_via, q)?;
        } else if only_varno(q, g)? {
            on_group = lappend(on_group, q)?;
        } else {
            return Ok(why_cstr(1));
        }
    }
    if !joined {
        return Ok(why_cstr(1));
    }
    let Some(c) = split_conditions(on_group, g, leg.key, 0)? else {
        return Ok(why_cstr(3));
    };
    let w1 = arm_predicate_why(p2u(leg.pred), c.rest, g, leg.rel, leg.member, 0)?;
    if !w1.is_null() {
        return Ok(w1);
    }
    let w2 = arm_predicate_why(
        p2u(leg.via_pred),
        on_via,
        m,
        leg.via_rel,
        leg.via_join,
        leg.via_member,
    )?;
    if !w2.is_null() {
        return Ok(w2);
    }
    *key_out = c.key;
    Ok(ptr::null())
}
fn one_path(a: u64, c: &Cond, varno: i32, leg: &CSiftScopeLeg) -> Result<u64, SiftError> {
    let s = copy_obj(a)?;
    let mut quals = if c.key != 0 {
        lcons(c.clause, c.rest)?
    } else {
        list_copy(c.rest)?
    };
    for i in 0..list_len(p2u(leg.pred))? {
        let pc = list_nth(p2u(leg.pred), i)?;
        if is_not_null(pc, 1, leg.member)? {
            let nn = copy_obj(pc)?;
            let _ = cat(2, nn, 1, 0, &[varno as u64, 0, 0, 0, 0, 0, 0, 1])?;
            quals = lappend(quals, nn)?;
        }
    }
    let qn = if quals != 0 {
        scope_pg::expression(quals, 0, 4)?[0]
    } else {
        0
    };
    let _ = cat(5, s, 7, 6, &[4, qn])?;
    Ok(s)
}
#[derive(Debug)]
pub struct UnionArmCtx {
    a: u64,
    b: u64,
    ra: u64,
    rb: u64,
    qa: u64,
    qb: u64,
    ga: i32,
    ma: i32,
    gb: i32,
    mb: i32,
    ca: Cond,
}
#[allow(clippy::too_many_arguments)]
pub fn match_union_inspect(
    q: u64,
    legs: &[CSiftScopeLeg; 2],
) -> Result<
    (
        bool,
        bool,
        bool,
        bool,
        UnionArmCtx,
        bool,
        bool,
        bool,
        bool,
        bool,
        bool,
    ),
    SiftError,
> {
    let q0 = scope_pg::query_fields(q, 0)?;
    let q1 = scope_pg::query_fields(q, 1)?;
    let q3 = scope_pg::query_fields(q, 3)?;
    let so = q1[0];
    let is_so = so != 0 && tag(so)? == 48;
    let so_info = if is_so {
        scope_pg::node_fields(so, 0, 23)?
    } else {
        [0; 4]
    };
    let hdr_ok_union = is_so && (so_info[0] & 1) != 0;
    let hdr_both_rtref = is_so && tag(so_info[1])? == 34 && tag(so_info[2])? == 34;
    let hdr_no_extra = q1[3] == 0 && q3[0] == 0 && q3[1] == 0 && q1[1] == 0 && q3[3] == 0;
    let hdr_is_all = is_so && (so_info[0] & 2) != 0;
    let mut ctx = UnionArmCtx {
        a: 0,
        b: 0,
        ra: 0,
        rb: 0,
        qa: 0,
        qb: 0,
        ga: 0,
        ma: 0,
        gb: 0,
        mb: 0,
        ca: Cond::default(),
    };
    if !hdr_ok_union || !hdr_both_rtref || !hdr_no_extra {
        return Ok((
            hdr_ok_union,
            hdr_both_rtref,
            hdr_no_extra,
            hdr_is_all,
            ctx,
            false,
            false,
            false,
            false,
            false,
            false,
        ));
    }
    let li = scope_pg::node_fields(so_info[1], 0, 14)?[0] as i32;
    let ri = scope_pg::node_fields(so_info[2], 0, 14)?[0] as i32;
    ctx.a = scope_pg::range_table(list_nth(q0[1], li - 1)?, 0)?[1];
    ctx.b = scope_pg::range_table(list_nth(q0[1], ri - 1)?, 0)?[1];
    let inspect_arm = |q: u64, r_out: &mut u64, q_out: &mut u64| -> Result<bool, SiftError> {
        if q != 0
            && let Some((r, qv)) = plain_arm(q)?
        {
            *r_out = r;
            *q_out = qv;
            return Ok(true);
        }
        Ok(false)
    };
    let pa = inspect_arm(ctx.a, &mut ctx.ra, &mut ctx.qa)?;
    let pb = inspect_arm(ctx.b, &mut ctx.rb, &mut ctx.qb)?;
    let a_first = pa && first_shape(ctx.a, ctx.ra, &legs[0])?;
    let b_first = pb && first_shape(ctx.b, ctx.rb, &legs[0])?;
    let a_second = if pa {
        if let Some((g, m)) = second_shape(ctx.a, ctx.ra, &legs[1])? {
            ctx.ga = g;
            ctx.ma = m;
            true
        } else {
            false
        }
    } else {
        false
    };
    let b_second = if pb {
        if let Some((g, m)) = second_shape(ctx.b, ctx.rb, &legs[1])? {
            ctx.gb = g;
            ctx.mb = m;
            true
        } else {
            false
        }
    } else {
        false
    };
    Ok((
        hdr_ok_union,
        hdr_both_rtref,
        hdr_no_extra,
        hdr_is_all,
        ctx,
        pa,
        pb,
        a_first,
        b_first,
        a_second,
        b_second,
    ))
}
#[allow(clippy::too_many_arguments)]
pub fn match_union_eval_arms(
    ctx: &mut UnionArmCtx,
    legs: &[CSiftScopeLeg; 2],
    swapped: bool,
    nested: bool,
    role_a_out: &mut u8,
    role_b_out: &mut u8,
    ka_out: &mut u64,
    kb_out: &mut u64,
    b_query_out: &mut u64,
    why_out: &mut *const c_char,
) -> Result<bool, SiftError> {
    if swapped {
        core::mem::swap(&mut ctx.a, &mut ctx.b);
        core::mem::swap(&mut ctx.qa, &mut ctx.qb);
        core::mem::swap(&mut ctx.ra, &mut ctx.rb);
        ctx.gb = ctx.ga;
        ctx.mb = ctx.ma;
    }
    *b_query_out = ctx.b;
    *why_out = first_path(
        ctx.a,
        list_nth_int(ctx.ra, 0)?,
        ctx.qa,
        &legs[0],
        &mut ctx.ca,
        role_a_out,
    )?;
    if !why_out.is_null() {
        return Ok(false);
    }
    *ka_out = ctx.ca.key;
    if !nested {
        let mut kb = 0u64;
        *why_out = second_path(ctx.b, ctx.gb, ctx.mb, ctx.qb, &legs[1], &mut kb, role_b_out)?;
        *kb_out = kb;
        return Ok(why_out.is_null());
    }
    Ok(true)
}
pub fn match_union_build_one_path(
    ctx: &UnionArmCtx,
    legs: &[CSiftScopeLeg; 2],
) -> Result<u64, SiftError> {
    one_path(ctx.a, &ctx.ca, list_nth_int(ctx.ra, 0)?, &legs[0])
}
