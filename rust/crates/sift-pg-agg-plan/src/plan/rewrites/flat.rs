//! Rust implementations of `flat_rewrite` (`FlatRewriteHost`) and
//! `union_collapse` (`UnionCollapseHost`), replacing
//! `src/host_pg/agg_plan_pl_flat_rewrite.c` and
//! `src/host_pg/agg_plan_pl_union_collapse.c`.

#![cfg(feature = "host-pg")]

use crate::plan::host::invoke;
use core::ffi::c_void;

use sift_abi::pg::{BOOLOID, BTEQUAL_STRATEGY_NUMBER};
use sift_host::SiftError;
use sift_plan_ir::flat_rewrite::{
    AggEmptyKind, KeyEqInput, LateralWrapKind, SubselectDecorKind, choose_lateral_wrap,
    classify_agg_empty,
};
use sift_plan_ir::flat_rewrite_driver::{
    FlatRewriteHost, find_join_for_rti, run_decor_subselect, run_flat_decorrelate,
    run_key_equality, run_one_table, run_split_ties,
};
use sift_plan_ir::pg_ast::{PgAstRead, PgPtr};

use crate::ile::unique_key::sift_agg_unique_key;
use crate::plan::abi::rewrite::{
    CSiftAggKey, QTW_DONT_COPY_QUERY, QTW_IGNORE_CTE_SUBQUERIES, RELKIND_RELATION,
    REWRITE_TAG_AGGREF as TAG_AGGREF, REWRITE_TAG_CONST as TAG_CONST,
    REWRITE_TAG_QUERY as TAG_QUERY, REWRITE_TAG_SUBLINK as TAG_SUBLINK, REWRITE_TAG_VAR as TAG_VAR,
    TAG_OPER_EXPR, TYPECACHE_BTREE_OPFAMILY, TYPECACHE_EQ_OPR, TYPECACHE_LT_OPR,
};
use crate::plan::bridge::ast_helpers::{
    add_nulling_relids_impl, add_sort_clause_impl, coll_det, group_exprs_ptr, ungroup_expr_impl,
};
use crate::plan::bridge::pg::bms_copy;
use crate::plan::bridge::pg::bms_is_subset;
use crate::plan::bridge::pg::bms_make_singleton;
use crate::plan::bridge::pg::copy_object;
use crate::plan::bridge::pg::expr_kids;
use crate::plan::bridge::pg::expr_replace_kids;
use crate::plan::bridge::pg::expr_type_mod_coll;
use crate::plan::bridge::pg::lappend;
use crate::plan::bridge::pg::list_concat_copy;
use crate::plan::bridge::pg::list_copy;
use crate::plan::bridge::pg::list_len;
use crate::plan::bridge::pg::list_make1;
use crate::plan::bridge::pg::list_make2;
use crate::plan::bridge::pg::list_member;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::list_to_vec;
use crate::plan::bridge::pg::make_alias;
use crate::plan::bridge::pg::make_ands_explicit;
use crate::plan::bridge::pg::make_ands_implicit;
use crate::plan::bridge::pg::make_from_expr;
use crate::plan::bridge::pg::make_int8_const;
use crate::plan::bridge::pg::make_null_const;
use crate::plan::bridge::pg::make_null_test;
use crate::plan::bridge::pg::make_opclause;
use crate::plan::bridge::pg::make_rtr;
use crate::plan::bridge::pg::make_var;
use crate::plan::bridge::pg::pg_equal;
use crate::plan::bridge::pg::pstrdup_bytes;
use crate::plan::bridge::pg::query_kids;
use crate::plan::bridge::pg::query_replace_kids;
use crate::plan::bridge::pg::rt_fetch;
use crate::plan::bridge::pg::run_pg;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::pg::tlist_add;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::PG_CATALOG_NAMESPACE;
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::order::latest::{sift_agg_grouped_topk, sift_agg_topk_limit};

pub use crate::plan::bridge::ir::PlIrHost;
pub use crate::plan::bridge::ir::cstr_str;
pub use crate::plan::bridge::ir::pg_ptr;
pub use crate::plan::bridge::ir::ptr_u;

// ---- Flat rewrite helpers ----

fn agg_empty_kind_rs(a: u64) -> Result<u8, SiftError> {
    let a0 = nodes::aggregate(a);
    let a1 = nodes::aggregate_options(a);
    let fnoid = a0[0] as u32;
    let fi = pg_try(69, &[u64::from(fnoid)])?;
    let nm = cstr_str(fi[0]);
    let is_pg_cat = fi[1] as u32 == PG_CATALOG_NAMESPACE;
    let lvl = a1[3] as u16 as u32;
    let is_norm = ((a1[3] >> 16) & 1) == 0;
    let has_lvl1 = pg_try(55, &[a, 2, 1])?[0] != 0;
    Ok(
        match classify_agg_empty(&nm, is_pg_cat, lvl, is_norm, has_lvl1) {
            AggEmptyKind::Other => 0,
            AggEmptyKind::NullOnEmpty => 1,
            AggEmptyKind::CountZero => 2,
        },
    )
}

fn empty_agg_mutator(n: u64, ok: &mut bool) -> Result<u64, SiftError> {
    if n == 0 || !*ok {
        return Ok(0);
    }
    crate::plan::cte::tree::mutate_expr(n, &mut |x| {
        if !*ok {
            return Ok(Some(0));
        }
        if tag_of(x) == TAG_AGGREF {
            let k = agg_empty_kind_rs(x)?;
            if k == 1 {
                let a0 = nodes::aggregate(x);
                return Ok(Some(make_null_const(
                    (a0[0] >> 32) as u32,
                    -1,
                    a0[1] as u32,
                )?));
            }
            if k == 2 {
                return Ok(Some(make_int8_const(0)?));
            }
            *ok = false;
            return Ok(Some(x));
        }
        Ok(None)
    })
}

fn lateral_empty_defaults(s: u64) -> Result<(u64, bool, bool), SiftError> {
    let mut defs = 0u64;
    let mut ok = true;
    let mut any_nonnull = false;
    for &te in crate::plan::cte::leaf::p_list_slice(read::query_target_list(s)) {
        let t = nodes::target_entry(te);
        if (t[2] >> 32) != 0 {
            defs = lappend(defs, 0)?;
            continue;
        }
        let rep = empty_agg_mutator(copy_object(t[0])?, &mut ok)?;
        if !ok {
            return Ok((0, false, false));
        }
        let c = pg_try(41, &[0, rep, 3])?[0];
        if tag_of(c) != TAG_CONST {
            return Ok((0, false, false));
        }
        let isnull = ((nodes::constant(c)[2] >> 32) & 1) != 0;
        defs = lappend(defs, if isnull { 0 } else { c })?;
        any_nonnull |= !isnull;
    }
    Ok((defs, true, any_nonnull))
}

fn whole_row_walk(n: u64, rti: u32, jrti: u32, depth: &mut i32) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag_of(n);
    if t == TAG_VAR {
        let v = nodes::var(n);
        let found = (v[2] as u32 as i32) == *depth
            && ((v[0] as u32) == rti || (jrti != 0 && (v[0] as u32) == jrti))
            && (v[1] as i64 as i16) <= 0;
        return Ok(found);
    }
    if t == TAG_QUERY {
        *depth += 1;
        let kids = query_kids(n, false, 0)?;
        let mut found = false;
        for k in kids {
            if whole_row_walk(k, rti, jrti, depth)? {
                found = true;
                break;
            }
        }
        *depth -= 1;
        return Ok(found);
    }
    for k in expr_kids(n, false)? {
        if whole_row_walk(k, rti, jrti, depth)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn make_join_expr(q: u64, jtype_code: u64, larg: u64, rarg: u64) -> Result<u64, SiftError> {
    let jrte = crate::plan::host::pg::make_or_copy(2, core::ptr::null_mut())? as u64;
    let j = crate::plan::host::pg::make_or_copy(5, core::ptr::null_mut())? as u64;
    set::rte_kind(jrte, 3);
    set::join_type(jrte, jtype_code);
    set::eref(jrte, make_alias(b"unnamed_join", 0)?);
    set::rte_flags(jrte, 0, 1);
    let rt = lappend(read::query_rtable(q), jrte)?;
    set::rtable(q, rt);
    set::join_identity(j, jtype_code, list_len(rt) as u64);
    set::join_args(j, larg, rarg);
    Ok(j)
}

fn make_case_when_expr(
    cond: u64,
    then_e: u64,
    else_e: u64,
    typ: u32,
    coll: u32,
) -> Result<u64, SiftError> {
    crate::plan::bridge::pg::make_case_when_node(cond, then_e, else_e, typ, coll)
}

fn coalesce_const(e: u64, def: u64) -> Result<u64, SiftError> {
    let ce = crate::plan::host::pg::make_or_copy(13, core::ptr::null_mut())? as u64;
    let k = nodes::constant(def);
    set::coalesce_type(ce, k[0], k[2] & 0xFFFF_FFFF);
    set::coalesce_args(ce, list_make2(e, copy_object(def)?)?);
    Ok(ce)
}

fn group_by_ties(
    g: u64,
    rte: u64,
    rti: u32,
    eqs: u64,
    rest: u64,
    group: bool,
) -> Result<u64, SiftError> {
    let mut names = 0u64;
    let mut on = 0u64;
    let mut junk = 0u64;
    let mut unique = false;
    let k = invoke::call!(sift_agg_topk_limit, int_ptr_ptr, g, p2u(&raw mut unique))? as i64 as i32;
    if k > 0 {
        let mut out_tl = 0u64;
        for &te in crate::plan::cte::leaf::p_list_slice(read::query_target_list(g)) {
            if (nodes::target_entry(te)[2] >> 32) != 0 {
                junk = lappend(junk, te)?;
            } else {
                out_tl = lappend(out_tl, te)?;
            }
        }
        set::target_list(g, out_tl);
    }
    set::query_quals(g, make_ands_explicit(rest)?);
    for &eq in crate::plan::cte::leaf::p_list_slice(eqs) {
        let (_, inv, _) = run_key_eq(eq)?;
        let mut tl = read::query_target_list(g);
        let resno = list_len(tl) + 1;
        let eo = nodes::operator(eq);
        let a0 = list_nth(eo[3], 0)?;
        let a1 = list_nth(eo[3], 1)?;
        let inner_left = pg_try(41, &[a0, 0, 5])?[0] == inv;
        let inner = if inner_left { a0 } else { a1 };
        let outer = copy_object(if inner_left { a1 } else { a0 })?;
        let _ = pg_try(47, &[outer, (-1i64) as u64, 1, 0, 0])?;
        let nm = pstrdup_bytes(format!("k{resno}").as_bytes())?;
        let key = tlist_add(&mut tl, copy_object(inner)?, nm, false)?;
        set::target_list(g, tl);
        if group {
            let gc = lappend(
                read::query_group_clause(g),
                add_sort_clause_impl(key, list_concat_copy(tl, junk)?, true)?,
            )?;
            set::group_clause(g, gc);
        }
        let v = pg_try(28, &[u64::from(rti), key, 0, 0, 5])?[0];
        let (l, r) = if inner_left { (v, outer) } else { (outer, v) };
        on = lappend(
            on,
            make_opclause(eo[0] as u32, BOOLOID, l, r, (eo[2] >> 32) as u32)?,
        )?;
    }
    for &te in crate::plan::cte::leaf::p_list_slice(read::query_target_list(g)) {
        let t = nodes::target_entry(te);
        let nm = if t[3] != 0 {
            t[3]
        } else {
            pstrdup_bytes(format!("c{}", t[1] as i64).as_bytes())?
        };
        names = lappend(names, pg_try(28, &[nm, 0, 0, 0, 8])?[0])?;
    }
    if k > 0 {
        let mut tl = read::query_target_list(g);
        for &te in crate::plan::cte::leaf::p_list_slice(junk) {
            let rn = (list_len(tl) + 1) as i16;
            let sref = nodes::target_entry(te)[2] as u32;
            set::target_position(te, rn as i64 as u64, u64::from(sref));
            tl = lappend(tl, te)?;
        }
        set::target_list(g, tl);
    }
    let sub = if k > 0 {
        invoke::call!(
            sift_agg_grouped_topk,
            ptr_ptr_i32_bool,
            g,
            k as i64 as u64,
            u64::from(unique)
        )?
    } else {
        g
    };
    set::rte_kind(rte, 2);
    set::subquery(rte, sub);
    set::rte_flags(rte, 0, 1);
    let aname = nodes::rte_source(rte)[2];
    let eref = if aname != 0 {
        pg_try(28, &[aname, names, 0, 0, 6])?[0]
    } else {
        make_alias(b"sift_decor", names)?
    };
    set::eref(rte, eref);
    Ok(on)
}

fn lookup_col_mut(n: u64, vars: u64, rti: u32, nulled: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    if tag_of(n) == TAG_VAR {
        let mut at = 0i32;
        while !pg_equal(list_nth(vars, at)?, n)? {
            at += 1;
        }
        let v0 = nodes::var(n);
        let v1 = nodes::var_source(n);
        let r = make_var(
            rti,
            (at + 1) as i16,
            (v0[2] >> 32) as u32,
            v1[0] as i64 as i32,
            v0[3] as u32,
            0,
        )?;
        set::var_nulling(r, nulled);
        return Ok(r);
    }
    let kids = expr_kids(n, true)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(lookup_col_mut(k, vars, rti, nulled)?);
    }
    expr_replace_kids(n, &nkids)
}

struct DecorState {
    q: u64,
    changed: bool,
    here: bool,
    in_where: bool,
    done: Vec<(u64, u64)>,
}

fn decor_mutator(n: u64, d: &mut DecorState) -> Result<u64, SiftError> {
    if n == 0 || tag_of(n) == TAG_QUERY {
        return Ok(n);
    }
    let t = tag_of(n);
    if t == TAG_SUBLINK {
        for &(orig, rep) in &d.done {
            if pg_equal(n, orig)? {
                return copy_object(rep);
            }
        }
        let slt = nodes::sublink(n)[0];
        if d.here && !(d.in_where && slt == 0) {
            let mut host = PlIrHost;
            if let Some((kind, eqs, rest)) = run_decor_subselect(&mut host, pg_ptr(n))? {
                let lookup = kind == SubselectDecorKind::UniqueLookup;
                let zero = kind == SubselectDecorKind::CountZeroAgg;
                let q = d.q;
                let g = read::sublink_select(n);
                let rte = crate::plan::host::pg::make_or_copy(2, core::ptr::null_mut())? as u64;
                let rti = (list_len(read::query_rtable(q)) + 1) as u32;
                let e = if lookup {
                    read::tle_expr(list_nth(read::query_target_list(g), 0)?)
                } else {
                    0
                };
                let orig_copy = copy_object(n)?;
                if slt == 0 {
                    set::target_list(g, 0);
                }
                let mut vars = 0u64;
                if lookup {
                    let pvc = pg_try(51, &[read::query_target_list(g), 0, 0, 0])?[0];
                    for &v in crate::plan::cte::leaf::p_list_slice(pvc) {
                        if !list_member(vars, v)? {
                            vars = lappend(vars, v)?;
                        }
                    }
                    let mut ntl = 0u64;
                    for v in list_to_vec(vars)? {
                        let nm = pstrdup_bytes(format!("c{}", list_len(ntl) + 1).as_bytes())?;
                        tlist_add(&mut ntl, copy_object(v)?, nm, false)?;
                    }
                    set::target_list(g, ntl);
                }
                set::alias(rte, make_alias(b"sift_decor", 0)?);
                let rt = lappend(read::query_rtable(q), rte)?;
                set::rtable(q, rt);
                let fl = read::from_list(read::query_jointree(q));
                let larg = if list_len(fl) == 1 {
                    list_nth(fl, 0)?
                } else {
                    make_from_expr(fl, 0)?
                };
                let j = make_join_expr(q, 1, larg, make_rtr(rti)?)?;
                let on = group_by_ties(g, rte, rti, ptr_u(eqs), ptr_u(rest), !lookup)?;
                set::join_quals(j, make_ands_explicit(on)?);
                set::from_list(q, list_make1(j)?);
                let jrti = (nodes::join(j)[0] >> 32) as i32;
                let nulled = bms_make_singleton(jrti)?;
                let col_te = list_nth(read::query_target_list(g), list_len(vars))?;
                let col = pg_try(28, &[u64::from(rti), col_te, 0, 0, 5])?[0];
                set::var_nulling(col, nulled);
                d.changed = true;
                let res = if lookup {
                    let lr = lookup_col_mut(e, vars, rti, nulled)?;
                    if tag_of(lr) == TAG_VAR {
                        lr
                    } else {
                        let (et, etm, ec) = expr_type_mod_coll(e)?;
                        make_case_when_expr(
                            make_null_test(col, true, -1)?,
                            lr,
                            make_null_const(et, etm, ec)?,
                            et,
                            ec,
                        )?
                    }
                } else if zero {
                    coalesce_const(col, make_int8_const(0)?)?
                } else if slt == 0 {
                    make_null_test(col, true, -1)?
                } else {
                    col
                };
                d.done.push((orig_copy, res));
                return Ok(res);
            }
        }
    }
    let saved = d.here;
    d.here |= t == TAG_AGGREF;
    let kids = expr_kids(n, true)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(decor_mutator(k, d)?);
    }
    d.here = saved;
    expr_replace_kids(n, &nkids)
}

fn wrap_lateral_mut(
    n: u64,
    lrti: u32,
    defs: u64,
    tlist: u64,
    pres_key: u64,
    depth: &mut i32,
) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    let t = tag_of(n);
    if t == TAG_VAR {
        let v0 = nodes::var(n);
        let att = v0[1] as i64 as i16;
        if (v0[2] as u32 as i32) == *depth
            && (v0[0] as u32) == lrti
            && att >= 1
            && i32::from(att) <= list_len(defs)
        {
            let def = list_nth(defs, i32::from(att) - 1)?;
            let is_cnt = if def != 0 {
                let te = list_nth(tlist, i32::from(att) - 1)?;
                let te_e = read::tle_expr(te);
                tag_of(te_e) == TAG_AGGREF && agg_empty_kind_rs(te_e)? == 2
            } else {
                false
            };
            match choose_lateral_wrap(def != 0, is_cnt) {
                LateralWrapKind::Coalesce => return coalesce_const(copy_object(n)?, def),
                LateralWrapKind::CaseIsNull => {
                    let kv = copy_object(pres_key)?;
                    let v1 = nodes::var_source(n);
                    set::var_level(kv, v0[2] & 0xFFFF_FFFF, (-1i64) as u64);
                    set::var_nulling(kv, bms_copy(v1[1])?);
                    return make_case_when_expr(
                        make_null_test(kv, false, -1)?,
                        copy_object(def)?,
                        copy_object(n)?,
                        (v0[2] >> 32) as u32,
                        v0[3] as u32,
                    );
                }
                LateralWrapKind::None => {}
            }
        }
        return Ok(n);
    }
    if t != TAG_QUERY {
        let kids = expr_kids(n, true)?;
        let mut nkids = Vec::with_capacity(kids.len());
        for k in kids {
            nkids.push(wrap_lateral_mut(k, lrti, defs, tlist, pres_key, depth)?);
        }
        return expr_replace_kids(n, &nkids);
    }
    *depth += 1;
    let kids = query_kids(n, true, 0)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(wrap_lateral_mut(k, lrti, defs, tlist, pres_key, depth)?);
    }
    *depth -= 1;
    query_replace_kids(n, &nkids, 0)
}

impl FlatRewriteHost for PlIrHost {
    fn node_may_raise(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        Ok(crate::ile::safety_pred::node_may_raise_impl(
            ptr_u(n) as *mut _
        )?)
    }

    fn contain_vars_lvl1(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        Ok(pg_try(55, &[ptr_u(n), 2, 1])?[0] != 0)
    }

    fn inspect_key_eq(&mut self, c: PgPtr) -> Result<(KeyEqInput, PgPtr, PgPtr), SiftError> {
        let u = ptr_u(c);
        let mut inp = KeyEqInput::default();
        let (mut lv, mut rv) = (0u64, 0u64);
        if tag_of(u) == TAG_OPER_EXPR {
            let eo = nodes::operator(u);
            if list_len(eo[3]) == 2 {
                let l = list_nth(eo[3], 0)?;
                let r = list_nth(eo[3], 1)?;
                let sl = pg_try(41, &[l, 0, 5])?[0];
                let sr = pg_try(41, &[r, 0, 5])?[0];
                inp.is_op_2args = true;
                inp.opno = eo[0] as u32;
                inp.inputcollid = (eo[2] >> 32) as u32;
                inp.l_is_var = tag_of(sl) == TAG_VAR;
                inp.r_is_var = tag_of(sr) == TAG_VAR;
                if inp.l_is_var && inp.r_is_var {
                    lv = sl;
                    rv = sr;
                    let lv0 = nodes::var(lv);
                    let rv0 = nodes::var(rv);
                    let lt = expr_type_mod_coll(l)?.0;
                    let rt = expr_type_mod_coll(r)?.0;
                    let key_t = if (lv0[2] as u32) == 0 { lt } else { rt };
                    let tc = pg_try(
                        83,
                        &[
                            u64::from(key_t),
                            (TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR | TYPECACHE_BTREE_OPFAMILY) as u64,
                            1,
                        ],
                    )?;
                    inp.l_levelsup = lv0[2] as u32;
                    inp.l_varno = lv0[0] as u32;
                    inp.l_attno = lv0[1] as i64 as i16;
                    inp.l_collid = lv0[3] as u32;
                    inp.r_levelsup = rv0[2] as u32;
                    inp.r_varno = rv0[0] as u32;
                    inp.r_attno = rv0[1] as i64 as i16;
                    inp.r_collid = rv0[3] as u32;
                    inp.op_strict = pg_try(70, &[u64::from(inp.opno)])?[1] != 0;
                    inp.l_type = lt;
                    inp.r_type = rt;
                    inp.lt_opr_valid = tc[1] != 0;
                    inp.eq_opr = tc[0] as u32;
                    let opf = tc[3] as u32;
                    if lt != rt && opf != 0 {
                        inp.cross_eq_opr = pg_try(
                            73,
                            &[
                                u64::from(opf),
                                u64::from(lt),
                                u64::from(rt),
                                BTEQUAL_STRATEGY_NUMBER as u64,
                                0,
                            ],
                        )?[0] as u32;
                    }
                }
            }
        }
        Ok((inp, pg_ptr(lv), pg_ptr(rv)))
    }

    fn query_quals_implicit(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let jt = read::query_jointree(ptr_u(q));
        let ql = make_ands_implicit(read::from_quals(jt))?;
        Ok(list_to_vec(ql)?.into_iter().map(pg_ptr).collect())
    }

    fn sublink_kind_and_sub(&self, sl: PgPtr) -> (bool, bool, PgPtr) {
        let s = nodes::sublink(ptr_u(sl));
        (s[0] == 3, s[0] == 0, pg_ptr(s[2]))
    }

    fn topk_limit(&mut self, s: PgPtr) -> Result<i32, SiftError> {
        Ok(invoke::call!(sift_agg_topk_limit, int_ptr_ptr, ptr_u(s), 0)? as i64 as i32)
    }

    fn count_nonjunk_tlist(&self, tlist: PgPtr) -> usize {
        pg_try(57, &[ptr_u(tlist), 0, 0, 5]).map_or(0, |o| o[0] as usize)
    }

    fn rel_scannable(&mut self, relid: u32) -> Result<bool, SiftError> {
        Ok(crate::ile::keys_src::rel_scannable_impl(relid)?)
    }

    fn unique_lookup_ok(&mut self, s: PgPtr, eqs: PgPtr) -> Result<bool, SiftError> {
        let su = ptr_u(s);
        let q0 = nodes::query(su);
        if ((q0[0] >> 1) & 1) != 0 || pg_try(55, &[q0[3], 2, 1])?[0] != 0 {
            return Ok(false);
        }
        let relid = nodes::rte(rt_fetch(1, q0[1])?)[1] as u32;
        let rk = pg_try(78, &[u64::from(relid), 0, 0, 0, 2])?[1] as u8;
        let has_sub = pg_try(78, &[u64::from(relid), 0, 0, 0, 1])?[3] != 0;
        if rk != RELKIND_RELATION || has_sub {
            return Ok(false);
        }
        let eq_vec = list_to_vec(ptr_u(eqs))?;
        let mut keys = Vec::with_capacity(eq_vec.len());
        for eq in eq_vec {
            let (_, inv, _) = run_key_eq(eq)?;
            let eo = nodes::operator(eq);
            let coll = (eo[2] >> 32) as u32;
            if !coll_det(coll)? {
                return Ok(false);
            }
            keys.push(CSiftAggKey {
                expr: u2p(inv),
                opno: eo[0] as u32,
                collid: coll,
                null_safe: false,
            });
        }
        Ok(invoke::call!(
            sift_agg_unique_key,
            bool_u32_u32_int_int_ptr,
            u64::from(relid),
            1,
            keys.len() as u64,
            0,
            p2u(keys.as_ptr())
        )? != 0)
    }

    fn tlist_empty_agg_kind(&mut self, s: PgPtr) -> Result<(bool, bool), SiftError> {
        let tl = list_to_vec(read::query_target_list(ptr_u(s)))?;
        let mut all_null = true;
        for &te in &tl {
            let e = read::tle_expr(te);
            if tag_of(e) != TAG_AGGREF || agg_empty_kind_rs(e)? != 1 {
                all_null = false;
            }
        }
        let mut count_zero = false;
        if !all_null && tl.len() == 1 {
            let t = nodes::target_entry(tl[0]);
            count_zero =
                (t[2] >> 32) == 0 && tag_of(t[0]) == TAG_AGGREF && agg_empty_kind_rs(t[0])? == 2;
        }
        Ok((all_null, count_zero))
    }

    fn copy_ungrouped_subquery(&mut self, sub: PgPtr) -> Result<PgPtr, SiftError> {
        let s = copy_object(ptr_u(sub))?;
        let q0 = nodes::query(s);
        if ((q0[0] >> 23) & 1) != 0 && list_len(q0[1]) == 2 {
            let last_rte = list_nth(q0[1], 1)?;
            if (nodes::rte(last_rte)[0] & 0xFF) == 7 {
                let ntl = ungroup_expr_impl(s, q0[3])?;
                set::target_list(s, ntl);
                set::rtable(
                    s,
                    crate::plan::host::pg::delete_last(q0[1] as *mut _)? as u64,
                );
                set::has_group_rte(s, 0);
            }
        }
        Ok(pg_ptr(s))
    }

    fn lateral_empty_defaults_ok(
        &mut self,
        q: PgPtr,
        lrti: u32,
        jrti: u32,
        s: PgPtr,
    ) -> Result<bool, SiftError> {
        let (_, mut ok, any_nn) = lateral_empty_defaults(ptr_u(s))?;
        if ok && any_nn {
            let mut depth = 0i32;
            let mut found = false;
            for k in query_kids(ptr_u(q), false, 0)? {
                if whole_row_walk(k, lrti, jrti, &mut depth)? {
                    found = true;
                    break;
                }
            }
            ok = !found;
        }
        Ok(ok)
    }

    fn lateral_keys_in_scope(&mut self, left: PgPtr, eqs: PgPtr) -> Result<bool, SiftError> {
        let outer = pg_try(51, &[0, ptr_u(eqs), 1, 1])?[0];
        let scope = pg_try(51, &[ptr_u(left), 0, 0, 3])?[0];
        bms_is_subset(outer, scope)
    }

    fn is_on_true_const(&self, quals: PgPtr) -> bool {
        let u = ptr_u(quals);
        if u == 0 {
            return true;
        }
        if tag_of(u) != TAG_CONST {
            return false;
        }
        let k = nodes::constant(u);
        ((k[2] >> 32) & 1) == 0 && k[3] != 0
    }

    fn emit_decorrelate_lateral(
        &mut self,
        q: PgPtr,
        lrti: u32,
        join_expr: PgPtr,
        g: PgPtr,
        eqs: PgPtr,
        rest: PgPtr,
    ) -> Result<(), SiftError> {
        let (qu, gu) = (ptr_u(q), ptr_u(g));
        let mut j = ptr_u(join_expr);
        let g0 = nodes::query(gu);
        let g1 = nodes::grouping(gu);
        let g2 = nodes::ordering(gu);
        let (defs, ok, any_nn) = if g1[0] == 0 && g2[2] == 0 && ((g0[0] >> 1) & 1) != 0 {
            lateral_empty_defaults(gu)?
        } else {
            (0, false, false)
        };
        if j == 0 {
            let fl = read::from_list(read::query_jointree(qu));
            let larg = if list_len(fl) == 2 {
                list_nth(fl, 0)?
            } else {
                make_from_expr(
                    crate::plan::host::pg::delete_last(list_copy(fl)? as *mut _)? as u64,
                    0,
                )?
            };
            j = make_join_expr(qu, 0, larg, make_rtr(lrti)?)?;
            set::from_list(qu, list_make1(j)?);
        }
        let j0 = nodes::join(j);
        if g1[0] == 0 && g2[2] == 0 && (j0[0] & 0xFFFF_FFFF) != 1 {
            let jrti = (j0[0] >> 32) as u32;
            let nulled = bms_make_singleton(jrti as i32)?;
            set::join_identity(j, 1, u64::from(jrti));
            let jrte = rt_fetch(jrti, read::query_rtable(qu))?;
            set::join_type(jrte, 1);
            add_nulling_relids_impl(qu, lrti, nulled)?;
            let jt = read::query_jointree(qu);
            j = ptr_u(find_join_for_rti(self, pg_ptr(jt), lrti));
        }
        let orig_tl = read::query_target_list(gu);
        let orig_len = list_len(orig_tl);
        let saved_tl = if ok && any_nn { list_copy(orig_tl)? } else { 0 };
        let lrte = rt_fetch(lrti, read::query_rtable(qu))?;
        let on = group_by_ties(gu, lrte, lrti, ptr_u(eqs), ptr_u(rest), true)?;
        set::join_quals(j, make_ands_explicit(on)?);
        if ok && any_nn {
            let te = list_nth(read::query_target_list(gu), orig_len)?;
            let pres_key = pg_try(28, &[u64::from(lrti), te, 0, 0, 5])?[0];
            let mut depth = 0i32;
            let flags = QTW_DONT_COPY_QUERY | QTW_IGNORE_CTE_SUBQUERIES;
            let kids = query_kids(qu, true, flags)?;
            let mut nkids = Vec::with_capacity(kids.len());
            for k in kids {
                nkids.push(wrap_lateral_mut(
                    k, lrti, defs, saved_tl, pres_key, &mut depth,
                )?);
            }
            let _ = query_replace_kids(qu, &nkids, flags)?;
        }
        Ok(())
    }

    fn run_decorrelate_level_pass(&mut self, q: PgPtr, is_flat: bool) -> Result<bool, SiftError> {
        let qu = ptr_u(q);
        let mut d = DecorState {
            q: qu,
            changed: false,
            here: true,
            in_where: false,
            done: Vec::new(),
        };
        let ge_ptr = unsafe { group_exprs_ptr(qu as *const sift_pg_sys::Query) };
        if !ge_ptr.is_null() {
            // SAFETY: `ge_ptr` points to `rte->groupexprs` (`List *`).
            let ge_val = unsafe { *ge_ptr as u64 };
            let nge = decor_mutator(ge_val, &mut d)?;
            // SAFETY: writable `List *` field on `RTE_GROUP`.
            unsafe { *ge_ptr = nge as *mut sift_pg_sys::List };
        }
        let gclause = read::query_group_clause(qu);
        for te in list_to_vec(read::query_target_list(qu))? {
            let sref = nodes::target_entry(te)[2] as u32;
            if pg_try(57, &[u64::from(sref), gclause, 0, 9])?[0] != 0 {
                d.here = true;
                let ne = decor_mutator(read::tle_expr(te), &mut d)?;
                set::target_expr(te, ne);
            }
        }
        d.in_where = true;
        d.here = true;
        let jt = read::query_jointree(qu);
        let nq = decor_mutator(read::from_quals(jt), &mut d)?;
        set::query_quals(qu, nq);
        d.in_where = false;
        d.here = false;
        let nh = decor_mutator(read::query_having_qual(qu), &mut d)?;
        set::having(qu, nh);
        d.here = is_flat;
        let ntl = decor_mutator(read::query_target_list(qu), &mut d)?;
        set::target_list(qu, ntl);
        Ok(d.changed)
    }
}

// ---- Rust-callable helpers + C-ABI entrypoints ----

pub fn run_key_eq(c: u64) -> Result<(bool, u64, u64), SiftError> {
    let mut host = PlIrHost;
    Ok(match run_key_equality(&mut host, pg_ptr(c))? {
        Some((i, o)) => (true, ptr_u(i), ptr_u(o)),
        None => (false, 0, 0),
    })
}

pub fn run_one_table_fn(s: u64) -> Result<bool, SiftError> {
    let mut host = PlIrHost;
    run_one_table(&mut host, pg_ptr(s))
}

pub fn run_split_ties_fn(s: u64) -> Result<(bool, u64, u64), SiftError> {
    let mut host = PlIrHost;
    Ok(match run_split_ties(&mut host, pg_ptr(s))? {
        Some((e, r)) => (true, ptr_u(e), ptr_u(r)),
        None => (false, 0, 0),
    })
}

pub unsafe fn sift_agg_key_equality(
    c: *mut c_void,
    in_v: *mut *mut c_void,
    out_v: *mut *mut c_void,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let (ok, i, o) = run_key_eq(p2u(c))?;
            if ok {
                if !in_v.is_null() {
                    *in_v = u2p(i);
                }
                if !out_v.is_null() {
                    *out_v = u2p(o);
                }
            }
            Ok(ok)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_one_table(s: *const c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || run_one_table_fn(p2u(s))) }
}

pub unsafe fn sift_agg_split_ties(
    s: *const c_void,
    eqs: *mut *mut c_void,
    rest: *mut *mut c_void,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let (ok, e, r) = run_split_ties_fn(p2u(s))?;
            if !eqs.is_null() {
                *eqs = u2p(e);
            }
            if !rest.is_null() {
                *rest = u2p(r);
            }
            Ok(ok)
        })
    }
}

pub unsafe extern "C" fn sift_agg_flat_decorrelate(q: *mut c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let mut host = PlIrHost;
            run_flat_decorrelate(&mut host, pg_ptr(p2u(q)), |h, rte| h.rte_info(rte).relid)
        })
    }
}
