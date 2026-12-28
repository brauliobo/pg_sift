use sift_abi::PgNode;
#[cfg(feature = "host-pg")]
pub mod pairs;
use crate::guard;
use crate::plan::abi::scope::{CScopePlan, CSiftScopeLeg};
use crate::plan::join::pg::u64_p;
use crate::plan::scope::dim_compose::pack_special_joins;
use crate::plan::scope::keys_cube::keys::pairs_attno;
use crate::plan::scope::match_driver::sift_agg_scope_match_two_paths;
use crate::plan::scope::periods::cover::reads_rel;
use crate::plan::scope::periods::{is_int_eq_op, is_not_null, is_var_att};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{
    PG_LOCK_NO_LOCK, bms_add, bms_copy, bms_count, bms_equal, bms_free, bms_is_empty,
    bms_is_member, bms_is_subset, bms_overlap, bms_singleton, bms_singleton_member, copy_obj,
    cstr_to_pg, expr_eq, expr_type_mod_coll, lappend, lappend_int, lcons, list_concat, list_copy,
    list_len, list_make1, list_member_oid, list_nth, list_nth_int, rel_at, rte_fetch,
    strip_relabel, tag, u2p,
};
use crate::plan::scope::refusals::sift_rs_scope_match_why;
use core::ffi::c_char;
use core::mem;
use core::ptr;
use sift_host::SiftError;
use sift_scope_plan::join_graph::classify_pairs_sjs;
use sift_scope_plan::match_core::{
    classify_arm_roles, key_equality_ok, key_operand_ok, plain_select_flags_ok,
};
#[inline]
pub fn scope_quals(quals: *mut PgNode) -> Result<u64, SiftError> {
    Ok(if quals.is_null() {
        0
    } else {
        (nodes::ands_implicit(quals)?) as usize as u64
    })
}
pub fn plain_select(
    q: *mut PgNode,
    allow_sublinks: bool,
    allow_distinct: bool,
) -> Result<bool, SiftError> {
    let q0 = scope_pg::query_shape(q)?;
    let q1 = scope_pg::query_clauses(q)?;
    let q2 = scope_pg::query_features(q)?;
    let q3 = scope_pg::query_limits(q)?;
    let mut has_resjunk = false;
    for i in 0..list_len(q0[3])? {
        if nodes::target_entry_fields(list_nth(q0[3], i)?)?.1 != 0 {
            has_resjunk = true;
            break;
        }
    }
    Ok(plain_select_flags_ok(
        sift_scope_plan::match_core::PlainSelectFlagsOkArgs {
            is_select: (q0[0] & 1) != 0,
            has_resjunk,
            has_aggs: (q2.0 & 1) != 0,
            has_win: (q2.0 & 2) != 0,
            has_sublinks: (q2.0 & 32) != 0,
            allow_sublinks,
            has_srfs: (q2.0 & 4) != 0,
            has_rls: (q2.0 & 8) != 0,
            has_group: q2.1 != 0,
            has_sort: !q1.3.is_null(),
            has_limit: q3.0 != 0,
            has_offset: q3.1 != 0,
            has_cte: !q1.1.is_null(),
            has_row_marks: q3.3 != 0,
            has_having: !q1.2.is_null(),
            has_distinct: q2.3 != 0,
            allow_distinct,
            has_setops: !q1.0.is_null(),
        },
    ))
}
fn roles_of(q: u64, member_rel: i32, member: i16, key_rel: i32, key: i16) -> Result<u8, SiftError> {
    let tl = scope_pg::query_shape(q as usize as *mut PgNode)?[3];
    let n = list_len(tl)?;
    let (mut m0, mut k0, mut j0) = (false, false, false);
    let (mut m1, mut k1, mut j1) = (false, false, false);
    if n >= 1 {
        let te = nodes::target_entry_fields(list_nth(tl, 0)?)?;
        m0 = is_var_att(te.0, member_rel, member)?;
        k0 = is_var_att(te.0, key_rel, key)?;
        j0 = te.1 != 0;
    }
    if n >= 2 {
        let te = nodes::target_entry_fields(list_nth(tl, 1)?)?;
        m1 = is_var_att(te.0, member_rel, member)?;
        k1 = is_var_att(te.0, key_rel, key)?;
        j1 = te.1 != 0;
    }
    Ok(classify_arm_roles(n as usize, m0, k0, j0, m1, k1, j1))
}
pub fn key_clause(c: u64, varno: i32, attno: i16, k_out: &mut u64) -> Result<bool, SiftError> {
    let t = tag(c)?;
    let (array, args, mut opno, collid) = if t == 3 {
        let o = nodes::op_expr_fields(c)?;
        (false, o.0, o.1 as u32, (o.3 >> 32) as u32)
    } else if t == 5 {
        let sa = nodes::scalar_array_op_fields(c)?;
        if sa.2 == 0 {
            return Ok(false);
        }
        (true, sa.0, sa.1 as u32, sa.3 as u32)
    } else {
        return Ok(false);
    };
    if list_len(args)? != 2 {
        return Ok(false);
    }
    let mut l = strip_relabel(list_nth(args, 0)?)?.1;
    let mut r = strip_relabel(list_nth(args, 1)?)?.1;
    if !array && !is_var_att(l, varno, attno)? && is_var_att(r, varno, attno)? {
        mem::swap(&mut l, &mut r);
        opno = nodes::operator_commutator(u64::from(opno))? as u32;
    }
    if opno == 0 || !is_var_att(l, varno, attno)? {
        return Ok(false);
    }
    let ltype = expr_type_mod_coll(l)?.0;
    let opf = tail::type_operators(u64::from(ltype), 0x200)?.0 as u32;
    let collatable = (nodes::type_collatable(u64::from(ltype))? & 1) != 0;
    let coll_det = collid == 0 || nodes::deterministic(u64::from(collid))? != 0;
    let strat = if opf != 0 {
        nodes::operator_strategy(u64::from(opno), u64::from(opf))? as i32
    } else {
        0
    };
    if !key_equality_ok(collatable, collid != 0, coll_det, opf != 0, strat) {
        return Ok(false);
    }
    let rty = expr_type_mod_coll(r)?.0;
    let elem_type = if array {
        nodes::type_element(u64::from(rty))? as u32
    } else {
        rty
    };
    let stable = nodes::has_vars(r as usize as *mut PgNode)? == 0
        && nodes::volatile(r as usize as *mut PgNode)? == 0
        && nodes::subplans(r as usize as *mut PgNode)? == 0;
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
    let args = nodes::op_expr_fields(c)?.0;
    let l = list_nth(args, 0)?;
    let r = list_nth(args, 1)?;
    Ok((is_var_att(l, v1, a1)? && is_var_att(r, v2, a2)?)
        || (is_var_att(l, v2, a2)? && is_var_att(r, v1, a1)?))
}
fn flatten_inner(n: u64, rtis: &mut *mut PgNode, quals: &mut u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag(n)?;
    if t == 34 {
        let rti = nodes::rangetblref_rtindex(n)? as i32;
        *rtis = lappend_int(*rtis, rti)?;
        return Ok(true);
    }
    if t == 33 {
        let f = nodes::fromexpr_fromlist_fields(n)?;
        *quals = list_concat(*quals, scope_quals(f.1)?)?;
        for i in 0..list_len(f.0 as usize as u64)? {
            if !flatten_inner(list_nth(f.0 as usize as u64, i)?, rtis, quals)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if t == 32 {
        let j = nodes::joinexpr_jointype_fields(n)?;
        if (j.0 & 0xFF) != 0 || (j.0 & 256) != 0 {
            return Ok(false);
        }
        *quals = list_concat(*quals, scope_quals(j.3 as usize as *mut PgNode)?)?;
        return Ok(flatten_inner(j.1, rtis, quals)? && flatten_inner(j.2, rtis, quals)?);
    }
    Ok(false)
}
pub fn plain_rel_rte(q: *mut PgNode, rtindex: i32, expected_rel: u32) -> Result<bool, SiftError> {
    let rtable = scope_pg::query_shape(q)?[1];
    let rte = list_nth(rtable, rtindex - 1)? as usize as *mut PgNode;
    let r0 = scope_pg::range_entry(rte)?;
    let r1 = scope_pg::range_relation(rte)?;
    let r2 = scope_pg::range_details(rte)?;
    let relid = r1.0 as u32;
    Ok((r0.0 & 0xF) == 5
        && (r1.1 as u8) == b'r'
        && (expected_rel == 0 || relid == expected_rel)
        && (r2.0 & 2) == 0
        && (r0.0 & 32) == 0
        && !((r2.0 & 1) != 0 && tail::has_subclass(u64::from(relid))? != 0)
        && nodes::relid_has_rls(u64::from(relid))? == 0)
}
pub fn only_varno(c: u64, varno: i32) -> Result<bool, SiftError> {
    let v = nodes::varnos(ptr::null_mut(), c)?;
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
            if out.key != 0
                && expr_eq(
                    c as usize as *mut PgNode,
                    out.clause as usize as *mut PgNode,
                )?
            {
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
fn arm_text(c: *mut PgNode, varno: i32, rel: u32) -> Result<String, SiftError> {
    let e = copy_obj((c) as usize as u64)?;
    let _ = cat::change_vars(e, varno as u64, 1)?;
    let p = cat::cat_ap_deparse(e as usize as *mut PgNode, u64::from(rel))?;
    Ok(unsafe { guard::cstr_or_empty(p.cast::<c_char>()) }.to_owned())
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
    pred: *mut PgNode,
    clauses: u64,
    varno: i32,
    nn1: i16,
    nn2: i16,
    mut extra_out: Option<&mut *mut PgNode>,
    mut missing_out: Option<&mut u64>,
) -> Result<bool, SiftError> {
    let p = strip_pred_nn(copy_obj((pred) as usize as u64)?, 1, nn1, nn2)?;
    let _ = cat::change_vars(p, 1, varno as u64)?;
    for i in 0..list_len(clauses)? {
        let c = list_nth(clauses, i)?;
        if p == 0 || nodes::implied(list_make1(c)?, p)? == 0 {
            if let Some(eo) = extra_out.as_mut() {
                **eo = c as usize as *mut PgNode;
            }
            return Ok(false);
        }
    }
    if p != 0 && (clauses == 0 || nodes::implied(p, clauses)? == 0) {
        if let Some(mo) = missing_out.as_mut() {
            **mo = p;
        }
        return Ok(false);
    }
    Ok(true)
}
fn arm_predicate_why(
    pred: *mut PgNode,
    rest: u64,
    varno: i32,
    rel: u32,
    nn1: i16,
    nn2: i16,
) -> Result<*const c_char, SiftError> {
    let (mut extra, mut missing) = (ptr::null_mut::<PgNode>(), 0u64);
    if pred_exact(
        pred,
        rest,
        varno,
        nn1,
        nn2,
        Some(unsafe { &mut *(&raw mut extra).cast() }),
        Some(&mut missing),
    )? {
        return Ok(ptr::null());
    }
    let rn_ptr = tail::relation_name(u64::from(rel))?;
    let rname = unsafe { guard::cstr_or_empty(rn_ptr.cast::<c_char>()) };
    let msg = if !extra.is_null() {
        let at = arm_text(extra.cast(), varno, rel)?;
        format!("an arm of the union on {rname}: the scope relation has another condition: {at}")
    } else {
        let ex = nodes::ands_explicit(missing)?;
        let at = arm_text(ex, varno, rel)?;
        format!(
            "an arm of the union on {rname}: the pairs of the scope are the rows of its unique btree that satisfy {at}: the statement does not state it"
        )
    };
    Ok(cstr_to_pg(&msg)?)
}
fn plain_arm(a: *mut PgNode) -> Result<Option<(*mut PgNode, *mut PgNode)>, SiftError> {
    let (mut rtis, mut quals) = (ptr::null_mut::<PgNode>(), 0u64);
    if plain_select(a, false, false)?
        && flatten_inner(
            scope_pg::query_shape(a)?[2],
            unsafe { &mut *(&raw mut rtis).cast() },
            &mut quals,
        )?
    {
        Ok(Some((rtis.cast(), quals as usize as *mut PgNode)))
    } else {
        Ok(None)
    }
}
fn first_shape(a: u64, rtis: u64, leg: &CSiftScopeLeg) -> Result<bool, SiftError> {
    Ok(list_len(rtis)? == 1
        && plain_rel_rte(a as usize as *mut PgNode, list_nth_int(rtis, 0)?, leg.rel)?)
}
fn second_shape(
    b: *mut PgNode,
    rtis: u64,
    leg: &CSiftScopeLeg,
) -> Result<Option<(i32, i32)>, SiftError> {
    if list_len(rtis)? != 2 {
        return Ok(None);
    }
    let (mut g, mut m) = (list_nth_int(rtis, 0)?, list_nth_int(rtis, 1)?);
    if !plain_rel_rte(b, g, leg.rel)? || !plain_rel_rte(b, m, leg.via_rel)? {
        mem::swap(&mut g, &mut m);
    }
    if plain_rel_rte(b, g, leg.rel)? && plain_rel_rte(b, m, leg.via_rel)? {
        Ok(Some((g, m)))
    } else {
        Ok(None)
    }
}
use self::sift_rs_scope_match_why as why_cstr;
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
    arm_predicate_why(leg.pred.cast(), c.rest, r, leg.rel, leg.member, 0)
}
fn second_path(
    b: u64,
    g: i32,
    m: i32,
    quals: u64,
    leg: &CSiftScopeLeg,
    key_out: &mut *mut PgNode,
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
    let w1 = arm_predicate_why(leg.pred.cast(), c.rest, g, leg.rel, leg.member, 0)?;
    if !w1.is_null() {
        return Ok(w1);
    }
    let w2 = arm_predicate_why(
        leg.via_pred.cast(),
        on_via,
        m,
        leg.via_rel,
        leg.via_join,
        leg.via_member,
    )?;
    if !w2.is_null() {
        return Ok(w2);
    }
    *key_out = c.key as usize as *mut PgNode;
    Ok(ptr::null())
}
fn one_path(a: u64, c: &Cond, varno: i32, leg: &CSiftScopeLeg) -> Result<*mut PgNode, SiftError> {
    let s = copy_obj(a)? as usize as *mut PgNode;
    let mut quals = if c.key != 0 {
        lcons(c.clause, c.rest)? as usize as u64
    } else {
        list_copy(c.rest as usize as *mut PgNode)?
    };
    for i in 0..list_len((leg.pred) as usize as u64)? {
        let pc = list_nth((leg.pred) as usize as u64, i)?;
        if is_not_null(pc, 1, leg.member)? {
            let nn = copy_obj(pc)?;
            let _ = cat::change_vars(nn, 1, varno as u64)?;
            quals = lappend(quals, nn)?;
        }
    }
    let qn = if quals != 0 {
        nodes::ands_explicit(quals)?
    } else {
        ptr::null_mut::<PgNode>().cast()
    };
    let _ = tail::set_query_jointree_fields(s, qn)?;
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
pub fn match_union_inspect(
    q: *mut PgNode,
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
    let q0 = scope_pg::query_shape(q)?;
    let q1 = scope_pg::query_clauses(q)?;
    let q3 = scope_pg::query_limits(q)?;
    let so = q1.0;
    let is_so = !so.is_null() && tag(u64_p(so))? == 48;
    let so_info = if is_so {
        nodes::setoperationstmt_op_fields(so)?
    } else {
        [0; 4]
    };
    let hdr_ok_union = is_so && (so_info[0] & 1) != 0;
    let hdr_both_rtref = is_so && tag(so_info[1])? == 34 && tag(so_info[2])? == 34;
    let hdr_no_extra = q1.3.is_null() && q3.0 == 0 && q3.1 == 0 && q1.1.is_null() && q3.3 == 0;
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
    let li = nodes::rangetblref_rtindex(so_info[1])? as i32;
    let ri = nodes::rangetblref_rtindex(so_info[2])? as i32;
    ctx.a = scope_pg::range_entry(list_nth(q0[1], li - 1)? as usize as *mut PgNode)?.1;
    ctx.b = scope_pg::range_entry(list_nth(q0[1], ri - 1)? as usize as *mut PgNode)?.1;
    let inspect_arm = |q: u64, r_out: &mut u64, q_out: &mut u64| -> Result<bool, SiftError> {
        if q != 0
            && let Some((r, qv)) = plain_arm(q as usize as *mut PgNode)?
        {
            *r_out = u64_p(r);
            *q_out = u64_p(qv);
            return Ok(true);
        }
        Ok(false)
    };
    let pa = inspect_arm(ctx.a, &mut ctx.ra, &mut ctx.qa)?;
    let pb = inspect_arm(ctx.b, &mut ctx.rb, &mut ctx.qb)?;
    let a_first = pa && first_shape(ctx.a, ctx.ra, &legs[0])?;
    let b_first = pb && first_shape(ctx.b, ctx.rb, &legs[0])?;
    let a_second = if pa {
        if let Some((g, m)) = second_shape(ctx.a as usize as *mut PgNode, ctx.ra, &legs[1])? {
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
        if let Some((g, m)) = second_shape(ctx.b as usize as *mut PgNode, ctx.rb, &legs[1])? {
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
#[derive(Debug)]
pub struct MatchUnionEvalArmsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub ctx: &'a0 mut UnionArmCtx,
    pub legs: &'a1 [CSiftScopeLeg; 2],
    pub swapped: bool,
    pub nested: bool,
    pub role_a_out: &'a2 mut u8,
    pub role_b_out: &'a3 mut u8,
    pub ka_out: &'a4 mut *mut PgNode,
    pub kb_out: &'a5 mut *mut PgNode,
    pub b_query_out: &'a6 mut *mut PgNode,
    pub why_out: &'a7 mut *const c_char,
}
pub fn match_union_eval_arms(
    MatchUnionEvalArmsArgs {
        ctx,
        legs,
        swapped,
        nested,
        role_a_out,
        role_b_out,
        ka_out,
        kb_out,
        b_query_out,
        why_out,
    }: MatchUnionEvalArmsArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> Result<bool, SiftError> {
    if swapped {
        mem::swap(&mut ctx.a, &mut ctx.b);
        mem::swap(&mut ctx.qa, &mut ctx.qb);
        mem::swap(&mut ctx.ra, &mut ctx.rb);
        ctx.gb = ctx.ga;
        ctx.mb = ctx.ma;
    }
    *b_query_out = ctx.b as usize as *mut PgNode;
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
    *ka_out = ctx.ca.key as usize as *mut PgNode;
    if !nested {
        let mut kb = ptr::null_mut::<PgNode>();
        *why_out = second_path(
            ctx.b,
            ctx.gb,
            ctx.mb,
            ctx.qb,
            &legs[1],
            unsafe { &mut *(&raw mut kb).cast() },
            role_b_out,
        )?;
        *kb_out = kb.cast();
        return Ok(why_out.is_null());
    }
    Ok(true)
}
pub fn match_union_build_one_path(
    ctx: &UnionArmCtx,
    legs: &[CSiftScopeLeg; 2],
) -> Result<*mut PgNode, SiftError> {
    one_path(ctx.a, &ctx.ca, list_nth_int(ctx.ra, 0)?, &legs[0])
}
