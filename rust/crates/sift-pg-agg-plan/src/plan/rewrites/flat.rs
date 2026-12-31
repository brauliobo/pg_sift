//! Rust implementations of `flat_rewrite` (`FlatRewriteHost`) and
//! `union_collapse` (`UnionCollapseHost`), replacing
//! `src/host_pg/agg_plan_pl_flat_rewrite.c` and
//! `src/host_pg/agg_plan_pl_union_collapse.c`.

#![cfg(feature = "host-pg")]

use crate::ile::{keys_src, safety};
use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::cte::{leaf, tree};
use crate::plan::host::rewrite::{catalog, throwing};
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_sys::pg as sys;

use sift_abi::pg::{BOOLOID, BTEQUAL_STRATEGY_NUMBER};
use sift_host::SiftError;
use sift_plan_ir::flat_rewrite::{
    AggEmptyKind, KeyEqInput, LateralWrapKind, SubselectDecorKind, choose_lateral_wrap, classify_agg_empty,
};
use sift_plan_ir::flat_rewrite_driver::{
    FlatRewriteHost, find_join_for_rti, run_decor_subselect, run_flat_decorrelate, run_key_equality, run_one_table,
    run_split_ties,
};
use sift_plan_ir::pg_ast::{PgAstRead, PgPtr};

use crate::abi::consts::INDEX_MAX_KEYS;
use crate::ile::unique_key::unique_index_on;
use crate::plan::abi::rewrite::{
    CSiftAggKey, QTW_DONT_COPY_QUERY, QTW_IGNORE_CTE_SUBQUERIES, RELKIND_RELATION, REWRITE_TAG_AGGREF as TAG_AGGREF,
    REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_QUERY as TAG_QUERY, REWRITE_TAG_SUBLINK as TAG_SUBLINK,
    REWRITE_TAG_VAR as TAG_VAR, TAG_OPER_EXPR, TYPECACHE_BTREE_OPFAMILY, TYPECACHE_EQ_OPR, TYPECACHE_LT_OPR,
};
use crate::plan::bridge::ast_helpers::{
    add_nulling_relids_impl, add_sort_clause_impl, coll_det, group_exprs_ptr, ungroup_expr_impl,
};
use crate::plan::bridge::pg::{
    bms_copy, bms_is_subset, bms_make_singleton, copy_object, expr_kids, expr_replace_kids, expr_type_mod_coll,
    lappend, list_concat_copy, list_copy, list_first, list_len, list_make1, list_make2, list_member, list_nth,
    list_to_vec, make_alias, make_ands_explicit, make_ands_implicit, make_from_expr, make_int8_const, make_null_const,
    make_null_test, make_opclause, make_rtr, make_var, pg_equal, pstrdup_bytes, query_kids, query_replace_kids,
    rt_fetch, run_pg, tag_of, tlist_add,
};
use crate::plan::consts::PG_CATALOG_NAMESPACE;
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;
use crate::plan::order::latest::{grouped_topk_impl, topk_limit_impl};

pub use crate::plan::bridge::ir::{PlIrHost, cstr_str, pg_ptr, ptr_u};

// ---- Flat rewrite helpers ----

fn agg_empty_kind_rs(a: Option<PgRef<'_, sys::Node>>) -> Result<u8, SiftError> {
    let a = super::node_ptr(a);

    let a0 = nodes::aggregate(a);
    let a1 = nodes::aggregate_options(a);
    let fnoid = a0[0] as u32;
    let fi = catalog::function_info(u64::from(fnoid))?;
    let nm = cstr_str(fi.0);
    let is_pg_cat = fi.1 as u32 == PG_CATALOG_NAMESPACE;
    let lvl = a1[3] as u16 as u32;
    let is_norm = ((a1[3] >> 16) & 1) == 0;
    let has_lvl1 = throwing::vars_at_level(a, 1)? != 0;
    Ok(match classify_agg_empty(&nm, is_pg_cat, lvl, is_norm, has_lvl1) {
        AggEmptyKind::Other => 0,
        AggEmptyKind::NullOnEmpty => 1,
        AggEmptyKind::CountZero => 2,
    })
}

fn empty_agg_mutator(n: Option<PgRef<'_, sys::Node>>, ok: &mut bool) -> Result<*mut PgNode, SiftError> {
    let n = super::node_ptr(n);

    if n.is_null() || !*ok {
        return Ok(ptr::null_mut());
    }
    tree::mutate_expr(n, &mut |x| {
        if !*ok {
            return Ok(Some(ptr::null_mut()));
        }
        if tag_of(x) == TAG_AGGREF {
            let k = agg_empty_kind_rs(unsafe { PgRef::from_raw(x.cast()) })?;
            if k == 1 {
                let a0 = nodes::aggregate(x);
                return Ok(Some(crate::pg::node_ptr(make_null_const((a0[0] >> 32) as u32, -1, a0[1] as u32)?)));
            }
            if k == 2 {
                return Ok(Some(crate::pg::node_ptr(make_int8_const(0)?)));
            }
            *ok = false;
            return Ok(Some(x));
        }
        Ok(None)
    })
}

fn lateral_empty_defaults(s: Option<PgRef<'_, sys::Query>>) -> Result<(*mut sift_abi::PgNode, bool, bool), SiftError> {
    let s = super::node_ptr(s);

    let mut defs = ptr::null_mut::<sift_abi::PgNode>();
    let mut ok = true;
    let mut any_nonnull = false;
    for &te in leaf::p_list_slice(read::query_target_list(s).cast()) {
        if read::tle_resjunk(te) != 0 {
            defs = leaf::p_lappend(defs, ptr::null_mut())?;
            continue;
        }
        let expr = crate::plan::host::pg::ast_copy(read::tle_expr(te))?;
        let rep = empty_agg_mutator(unsafe { PgRef::from_raw(expr.cast()) }, &mut ok)?;
        if !ok {
            return Ok((ptr::null_mut(), false, false));
        }
        let c = throwing::eval_const(ptr::null_mut::<sift_abi::PgNode>(), rep)?;
        if tag_of(c) != TAG_CONST {
            return Ok((ptr::null_mut(), false, false));
        }
        let isnull = ((nodes::constant(c)[2] >> 32) & 1) != 0;
        defs = leaf::p_lappend(defs, if isnull { ptr::null_mut() } else { c })?;
        any_nonnull |= !isnull;
    }
    Ok((defs.cast(), true, any_nonnull))
}

fn whole_row_walk(n: Option<PgRef<'_, sys::Node>>, rti: u32, jrti: u32, depth: &mut i32) -> Result<bool, SiftError> {
    let Some(n) = n else { return Ok(false) };
    let n = n.as_ptr().cast::<sift_abi::PgNode>();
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
            if whole_row_walk(unsafe { PgRef::from_raw(k.cast()) }, rti, jrti, depth)? {
                found = true;
                break;
            }
        }
        *depth -= 1;
        return Ok(found);
    }
    for k in expr_kids(n, false)? {
        if whole_row_walk(unsafe { PgRef::from_raw(k.cast()) }, rti, jrti, depth)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn make_join_expr(
    q: Option<PgRef<'_, sys::Query>>,
    jtype_code: u64,
    larg: Option<PgRef<'_, sys::Node>>,
    rarg: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let q = super::node_ptr(q);
    let larg = super::node_ptr(larg);

    let jrte = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
    let j = crate::plan::host::pg::make_or_copy(5, ptr::null_mut())?;
    set::rte_kind(jrte, 3);
    set::join_type(jrte, jtype_code);
    set::eref(jrte, make_alias(b"unnamed_join", ptr::null_mut())?);
    set::rte_flags(jrte, 0, 1);
    let rt = leaf::p_lappend(read::query_rtable(q).cast(), jrte.cast())?;
    set::rtable(q, rt);
    set::join_identity(j, jtype_code, list_len(rt) as u64);
    set::join_args(j, larg as usize as u64, rarg);
    Ok(j)
}

use crate::plan::bridge::pg::make_case_when_node as make_case_when_expr;

fn coalesce_const(e: u64, def: Option<PgRef<'_, sys::Node>>) -> Result<u64, SiftError> {
    let def = super::node_ptr(def);

    let ce = crate::plan::host::pg::make_or_copy(13, ptr::null_mut())?;
    let k = nodes::constant(def);
    set::coalesce_type(ce, k[0], k[2] & 0xFFFF_FFFF);
    set::coalesce_args(ce, list_make2(e, copy_object(def)?)?);
    Ok(ce as usize as u64)
}

fn group_by_ties(
    g: Option<PgRef<'_, sys::Query>>,
    rte: Option<PgRef<'_, sys::Node>>,
    rti: u32,
    eqs: PgListRef<'_, sys::Node>,
    rest: PgListRef<'_, sys::Node>,
    group: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let g = super::node_ptr(g);
    let rte = super::node_ptr(rte);
    let eqs = eqs.as_ptr().cast::<sift_abi::PgNode>();
    let rest = rest.as_ptr().cast::<sift_abi::PgNode>();

    let mut names = ptr::null_mut::<sift_abi::PgNode>();
    let mut on = ptr::null_mut::<sift_abi::PgNode>();
    let mut junk = ptr::null_mut::<sift_abi::PgNode>();
    let (k, unique_opt) = topk_limit_impl(g)?;
    let unique = unique_opt.unwrap_or(false);
    if k > 0 {
        let mut out_tl = ptr::null_mut::<sift_abi::PgNode>();
        for &te in leaf::p_list_slice(read::query_target_list(g).cast()) {
            if read::tle_resjunk(te) != 0 {
                junk = leaf::p_lappend(junk, te)?;
            } else {
                out_tl = leaf::p_lappend(out_tl, te)?;
            }
        }
        set::target_list(g, out_tl.cast());
    }
    set::query_quals(g, make_ands_explicit(rest)?);
    for &eq in leaf::p_list_slice(eqs) {
        let (_, inv, _) = run_key_eq(eq as usize as u64)?;
        let mut tl = read::query_target_list(g);
        let resno = list_len(tl.cast()) + 1;
        let eo = nodes::operator(eq);
        let a0 = list_first(crate::pg::node_ptr(eo[3]))?.cast::<c_void>();
        let a1 = list_nth(crate::pg::node_ptr(eo[3]), 1)?.cast::<c_void>();
        let inner_left = throwing::strip_relabel(a0.cast())? == inv;
        let inner = if inner_left { a0 } else { a1 };
        let outer = copy_object(if inner_left { a1.cast() } else { a0.cast() })?;
        let _ = throwing::increment_levels(outer, (-1i64) as u64, 1)?;
        let nm = pstrdup_bytes(format!("k{resno}").as_bytes())?;
        let key = tlist_add(&mut tl, copy_object(inner.cast())?, nm, false)?;
        set::target_list(g, tl.cast());
        if group {
            let gc = lappend(
                read::query_group_clause(g).cast(),
                add_sort_clause_impl(key, list_concat_copy(tl.cast(), junk.cast())?, true)?,
            )?;
            set::group_clause(g, gc);
        }
        let v = throwing::var_from_entry(u64::from(rti), key)?;
        let (l, r) = if inner_left { (v, outer) } else { (outer, v) };
        on = (lappend(on.cast(), make_opclause(eo[0] as u32, BOOLOID, l, r, (eo[2] >> 32) as u32)?)?).cast();
    }
    for &te in leaf::p_list_slice(read::query_target_list(g).cast()) {
        let name = read::tle_resname(te);
        let nm = if !name.is_null() {
            name.cast()
        } else {
            pstrdup_bytes(format!("c{}", read::tle_resno(te) as i64).as_bytes())?
        };
        names = lappend(names.cast(), throwing::make_string(nm)?)?.cast();
    }
    if k > 0 {
        let mut tl = read::query_target_list(g).cast::<c_void>();
        for &te in leaf::p_list_slice(junk.cast()) {
            let rn = (list_len(tl.cast()) + 1) as i16;
            let sref = read::tle_sortgroupref(te) as u32;
            set::target_position(te as usize as u64, rn as i64 as u64, u64::from(sref));
            tl = leaf::p_lappend(tl.cast(), te)?.cast();
        }
        set::target_list(g, tl.cast());
    }
    let sub = if k > 0 { grouped_topk_impl(g, k, unique)? } else { g };
    set::rte_kind(rte, 2);
    set::subquery(rte, sub);
    set::rte_flags(rte, 0, 1);
    let aname = crate::pg::node_ptr(nodes::rte_source(rte)[2]);
    let eref = if !aname.is_null() {
        throwing::make_alias(aname, names.cast())?
    } else {
        make_alias(b"sift_decor", names.cast())?
    };
    set::eref(rte, eref);
    Ok(on.cast())
}

fn lookup_col_mut(
    n: Option<PgRef<'_, sys::Node>>,
    vars: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
    rti: u32,
    nulled: PgSet<'_>,
) -> Result<u64, SiftError> {
    let Some(n) = n else { return Ok(0) };
    let n = n.as_ptr().cast::<sift_abi::PgNode>();
    if tag_of(n) == TAG_VAR {
        let mut at = 0i32;
        for (idx, v) in vars.iter().flatten().enumerate() {
            if pg_equal(v.as_ptr().cast(), n)? {
                at = idx as i32;
                break;
            }
        }
        let v0 = nodes::var(n);
        let v1 = nodes::var_source(n);
        let r = make_var(rti, (at + 1) as i16, (v0[2] >> 32) as u32, v1[0] as i64 as i32, v0[3] as u32, 0)?;
        set::var_nulling(r, nulled.as_ptr().cast());
        return Ok(r);
    }
    let kids = expr_kids(n, true)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(lookup_col_mut(unsafe { PgRef::from_raw(k.cast()) }, vars, rti, nulled)?);
    }
    expr_replace_kids(n, &nkids)
}

struct DecorState<'a> {
    q: PgRef<'a, sys::Query>,
    changed: bool,
    here: bool,
    in_where: bool,
    done: Vec<(PgRef<'a, sys::Node>, PgRef<'a, sys::Node>)>,
}

fn decor_mutator(n: Option<PgRef<'_, sys::Node>>, d: &mut DecorState<'_>) -> Result<u64, SiftError> {
    let n = super::node_ptr(n);

    if n.is_null() || tag_of((n).cast()) == TAG_QUERY {
        return Ok((n) as usize as u64);
    }
    let t = tag_of((n).cast());
    if t == TAG_SUBLINK {
        for &(orig, rep) in &d.done {
            if pg_equal(n.cast(), orig.as_ptr().cast())? {
                return copy_object(rep.as_ptr().cast());
            }
        }
        let slt = nodes::sublink(n.cast())[0];
        if d.here && !(d.in_where && slt == 0) {
            let mut host = PlIrHost;
            if let Some((kind, eqs, rest)) = run_decor_subselect(&mut host, PgPtr::new(n))? {
                let lookup = kind == SubselectDecorKind::UniqueLookup;
                let zero = kind == SubselectDecorKind::CountZeroAgg;
                let q = d.q.as_ptr().cast::<sift_abi::PgNode>();
                let g = read::sublink_select(n);
                let rte = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
                let rti = (list_len(read::query_rtable(q).cast()) + 1) as u32;
                let e = if lookup {
                    (read::tle_expr(list_first((read::query_target_list(g)).cast())?.cast::<c_void>())).cast::<c_void>()
                } else {
                    ptr::null_mut()
                };
                let orig_copy = crate::pg::node_ptr(copy_object((n).cast())?);
                if slt == 0 {
                    set::target_list(g.cast(), ptr::null_mut());
                }
                let mut vars = ptr::null_mut::<sift_abi::PgNode>();
                if lookup {
                    let pvc = throwing::var_clause(read::query_target_list(g).cast(), 0)?;
                    for &v in leaf::p_list_slice(pvc) {
                        if !list_member(vars.cast(), v)? {
                            vars = leaf::p_lappend(vars, v)?;
                        }
                    }
                    let mut ntl = ptr::null_mut::<sift_abi::PgList>();
                    for v in list_to_vec(vars.cast())? {
                        let nm = pstrdup_bytes(format!("c{}", list_len(ntl.cast()) + 1).as_bytes())?;
                        tlist_add(&mut ntl, copy_object(crate::pg::node_ptr(v))?, nm, false)?;
                    }
                    set::target_list(g.cast(), ntl.cast());
                }
                set::alias(rte, make_alias(b"sift_decor", ptr::null_mut())?);
                let rt = leaf::p_lappend(read::query_rtable(q).cast(), rte.cast())?;
                set::rtable(q, rt);
                let fl = read::from_list(read::query_jointree(q)).cast::<c_void>();
                let larg = if list_len(fl.cast()) == 1 {
                    list_first(fl.cast())?.cast::<c_void>()
                } else {
                    make_from_expr(fl.cast(), 0)?.cast()
                };
                let j = make_join_expr(Some(d.q), 1, unsafe { PgRef::from_raw(larg.cast()) }, make_rtr(rti)?)?;
                let (g_ref, rte_ref, eq_list, rest_list) = unsafe {
                    (
                        PgRef::from_raw(g.cast()),
                        PgRef::from_raw(rte.cast()),
                        PgListRef::from_raw(eqs.cast()),
                        PgListRef::from_raw(rest.cast()),
                    )
                };
                let on = group_by_ties(g_ref, rte_ref, rti, eq_list, rest_list, !lookup)?;
                set::join_quals(j, make_ands_explicit(on)?);
                set::from_list(q, list_make1(j)?);
                let jrti = (nodes::join(j)[0] >> 32) as i32;
                let nulled = bms_make_singleton(jrti)?;
                let col_te = list_nth((read::query_target_list(g)).cast(), list_len(vars.cast()))?.cast::<c_void>();
                let col = throwing::var_from_entry(u64::from(rti), col_te.cast())?;
                set::var_nulling(col, nulled);
                d.changed = true;
                let res = if lookup {
                    let (expr, columns, nulling) = unsafe {
                        (PgRef::from_raw(e.cast()), PgListRef::from_raw(vars.cast()), PgSet::from_raw(nulled.cast()))
                    };
                    let lr = lookup_col_mut(expr, columns, rti, nulling)?;
                    if tag_of(crate::pg::node_ptr(lr)) == TAG_VAR {
                        lr
                    } else {
                        let (et, etm, ec) = expr_type_mod_coll(e.cast())?;
                        make_case_when_expr(make_null_test(col, true, -1)?, lr, make_null_const(et, etm, ec)?, et, ec)?
                    }
                } else if zero {
                    coalesce_const(col, unsafe { PgRef::from_raw((crate::pg::node_ptr(make_int8_const(0)?)).cast()) })?
                } else if slt == 0 {
                    make_null_test(col, true, -1)?
                } else {
                    col
                };
                if let (Some(orig), Some(rep)) =
                    unsafe { (PgRef::from_raw(orig_copy.cast()), PgRef::from_raw(crate::pg::node_ptr(res).cast())) }
                {
                    d.done.push((orig, rep));
                }
                return Ok(res);
            }
        }
    }
    let saved = d.here;
    d.here |= t == TAG_AGGREF;
    let kids = expr_kids((n).cast(), true)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(decor_mutator(unsafe { PgRef::from_raw(k.cast()) }, d)?);
    }
    d.here = saved;
    expr_replace_kids((n).cast(), &nkids)
}

fn wrap_lateral_mut(
    n: Option<PgRef<'_, sys::Node>>,
    lrti: u32,
    defs: PgListRef<'_, sys::Node>,
    tlist: PgListRef<'_, sys::Node>,
    pres_key: Option<PgRef<'_, sys::Node>>,
    depth: &mut i32,
) -> Result<u64, SiftError> {
    let Some(n) = n else { return Ok(0) };
    let n = n.as_ptr().cast::<sift_abi::PgNode>();
    let t = tag_of(n);
    if t == TAG_VAR {
        let v0 = nodes::var(n);
        let att = v0[1] as i64 as i16;
        if (v0[2] as u32 as i32) == *depth && (v0[0] as u32) == lrti && att >= 1 && i32::from(att) <= defs.len() as i32
        {
            let def = list_nth(defs.as_ptr().cast(), i32::from(att) - 1)?.cast::<c_void>();
            let is_cnt = if !def.is_null() {
                let te = list_nth(tlist.as_ptr().cast(), i32::from(att) - 1)?.cast::<c_void>();
                let te_e = (read::tle_expr(te)).cast::<c_void>();
                tag_of(te_e.cast()) == TAG_AGGREF && agg_empty_kind_rs(unsafe { PgRef::from_raw(te_e.cast()) })? == 2
            } else {
                false
            };
            match choose_lateral_wrap(!def.is_null(), is_cnt) {
                LateralWrapKind::Coalesce => {
                    return coalesce_const(copy_object(n)?, unsafe { PgRef::from_raw(def.cast()) });
                }
                LateralWrapKind::CaseIsNull => {
                    let kv = copy_object(pres_key.map_or(ptr::null_mut(), |p| p.as_ptr().cast()))?;
                    let v1 = nodes::var_source(n);
                    set::var_level(crate::pg::node_ptr(kv), v0[2] & 0xFFFF_FFFF, (-1i64) as u64);
                    set::var_nulling(kv, bms_copy(v1[1])?);
                    return make_case_when_expr(
                        make_null_test(kv, false, -1)?,
                        copy_object(def.cast())?,
                        copy_object(n)?,
                        (v0[2] >> 32) as u32,
                        v0[3] as u32,
                    );
                }
                LateralWrapKind::None => {}
            }
        }
        return Ok(n as usize as u64);
    }
    if t != TAG_QUERY {
        let mut wrap = |kid: *mut sift_abi::PgNode| {
            wrap_lateral_mut(unsafe { PgRef::from_raw(kid.cast()) }, lrti, defs, tlist, pres_key, depth)
        };
        let nkids = expr_kids(n, true)?.into_iter().map(&mut wrap).collect::<Result<Vec<_>, _>>()?;
        return expr_replace_kids(n, &nkids);
    }
    *depth += 1;
    let kids = query_kids(n, true, 0)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(wrap_lateral_mut(unsafe { PgRef::from_raw(k.cast()) }, lrti, defs, tlist, pres_key, depth)?);
    }
    *depth -= 1;
    query_replace_kids(n, &nkids, 0)
}

impl FlatRewriteHost for PlIrHost {
    fn inspect_key_eq(&mut self, c: PgPtr) -> Result<(KeyEqInput, PgPtr, PgPtr), SiftError> {
        let u = (c.node()).cast::<c_void>();
        let mut inp = KeyEqInput::default();
        let (mut lv, mut rv) = (ptr::null_mut::<sift_abi::PgNode>(), ptr::null_mut::<sift_abi::PgNode>());
        if tag_of(u.cast()) == TAG_OPER_EXPR {
            let eo = nodes::operator(u.cast());
            if list_len(crate::pg::node_ptr(eo[3])) == 2 {
                let l = list_first(crate::pg::node_ptr(eo[3]))?.cast::<c_void>();
                let r = list_nth(crate::pg::node_ptr(eo[3]), 1)?.cast::<c_void>();
                let sl = throwing::strip_relabel(l.cast())?;
                let sr = throwing::strip_relabel(r.cast())?;
                inp.is_op_2args = true;
                inp.opno = eo[0] as u32;
                inp.inputcollid = (eo[2] >> 32) as u32;
                inp.l_is_var = tag_of(sl) == TAG_VAR;
                inp.r_is_var = tag_of(sr) == TAG_VAR;
                if inp.l_is_var && inp.r_is_var {
                    lv = sl.cast();
                    rv = sr.cast();
                    let lv0 = nodes::var(lv.cast());
                    let rv0 = nodes::var(rv.cast());
                    let lt = expr_type_mod_coll(l.cast())?.0;
                    let rt = expr_type_mod_coll(r.cast())?.0;
                    let key_t = if (lv0[2] as u32) == 0 { lt } else { rt };
                    let tc = catalog::type_cache(
                        u64::from(key_t),
                        (TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR | TYPECACHE_BTREE_OPFAMILY) as u64,
                    )?;
                    inp.l_levelsup = lv0[2] as u32;
                    inp.l_varno = lv0[0] as u32;
                    inp.l_attno = lv0[1] as i64 as i16;
                    inp.l_collid = lv0[3] as u32;
                    inp.r_levelsup = rv0[2] as u32;
                    inp.r_varno = rv0[0] as u32;
                    inp.r_attno = rv0[1] as i64 as i16;
                    inp.r_collid = rv0[3] as u32;
                    inp.op_strict = catalog::operator_info(u64::from(inp.opno))?[1] != 0;
                    inp.l_type = lt;
                    inp.r_type = rt;
                    inp.lt_opr_valid = tc.1 != 0;
                    inp.eq_opr = tc.0 as u32;
                    let opf = tc.3 as u32;
                    if lt != rt && opf != 0 {
                        inp.cross_eq_opr = catalog::family_member(
                            u64::from(opf),
                            u64::from(lt),
                            u64::from(rt),
                            BTEQUAL_STRATEGY_NUMBER as u64,
                        )? as u32;
                    }
                }
            }
        }
        Ok((inp, PgPtr::new(lv), PgPtr::new(rv)))
    }

    fn query_quals_implicit(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let jt = read::query_jointree(q.node());
        let ql = make_ands_implicit(read::from_quals(jt).cast())?;
        Ok(list_to_vec(ql.cast())?.into_iter().map(pg_ptr).collect())
    }

    fn sublink_kind_and_sub(&self, sl: PgPtr) -> (bool, bool, PgPtr) {
        let s = nodes::sublink(sl.cast());
        (s[0] == 3, s[0] == 0, pg_ptr(s[2]))
    }

    fn unique_lookup_ok(&mut self, s: PgPtr, eqs: PgPtr) -> Result<bool, SiftError> {
        let su = s.cast::<c_void>();
        let q0 = nodes::query(su.cast());
        if ((q0[0] >> 1) & 1) != 0 || throwing::vars_at_level(crate::pg::node_ptr(q0[3]), 1)? != 0 {
            return Ok(false);
        }
        let relid = nodes::rte(rt_fetch(1, crate::pg::node_ptr(q0[1]))?.cast())[1] as u32;
        let rk = catalog::relation_name(u64::from(relid))?.1 as u8;
        let has_sub = catalog::attribute_type(u64::from(relid), 0)?.1 != 0;
        if rk != RELKIND_RELATION || has_sub {
            return Ok(false);
        }
        let eq_vec = list_to_vec(eqs.cast())?;
        let mut keys = Vec::with_capacity(eq_vec.len());
        for eq in eq_vec {
            let (_, inv, _) = run_key_eq(eq)?;
            let eo = nodes::operator(crate::pg::node_ptr(eq));
            let coll = (eo[2] >> 32) as u32;
            if !coll_det(coll)? {
                return Ok(false);
            }
            keys.push(CSiftAggKey {
                expr: inv.cast_const().cast(),
                opno: eo[0] as u32,
                collid: coll,
                null_safe: false,
            });
        }
        unique_index_on(relid, 1, keys.len(), 0, &keys, ptr::null(), INDEX_MAX_KEYS as i32)
    }

    fn tlist_empty_agg_kind(&mut self, s: PgPtr) -> Result<(bool, bool), SiftError> {
        let tl = list_to_vec(read::query_target_list(s.node()))?;
        let mut all_null = true;
        for &te in &tl {
            let e = (read::tle_expr(crate::pg::node_ptr(te))).cast::<c_void>();
            if tag_of(e.cast()) != TAG_AGGREF || agg_empty_kind_rs(unsafe { PgRef::from_raw(e.cast()) })? != 1 {
                all_null = false;
            }
        }
        let mut count_zero = false;
        if !all_null && tl.len() == 1 {
            let t = nodes::target_entry(tl[0]);
            count_zero = (t[2] >> 32) == 0
                && tag_of(crate::pg::node_ptr(t[0])) == TAG_AGGREF
                && agg_empty_kind_rs(unsafe { PgRef::from_raw((crate::pg::node_ptr(t[0])).cast()) })? == 2;
        }
        Ok((all_null, count_zero))
    }

    fn copy_ungrouped_subquery(&mut self, sub: PgPtr) -> Result<PgPtr, SiftError> {
        let s = crate::pg::node_ptr(copy_object((sub.node()).cast())?);
        let q0 = nodes::query(s.cast());
        if ((q0[0] >> 23) & 1) != 0 && list_len(crate::pg::node_ptr(q0[1])) == 2 {
            let last_rte = list_nth(crate::pg::node_ptr(q0[1]), 1)?.cast::<c_void>();
            if (nodes::rte(last_rte.cast())[0] & 0xFF) == 7 {
                let ntl = crate::pg::node_ptr(ungroup_expr_impl(s.cast(), crate::pg::node_ptr(q0[3]))?);
                set::target_list(s.cast(), ntl);
                set::rtable(s.cast(), crate::plan::host::pg::delete_last(q0[1] as *mut _)?);
                set::has_group_rte(s.cast(), 0);
            }
        }
        Ok(PgPtr::new(s))
    }

    fn lateral_empty_defaults_ok(&mut self, q: PgPtr, lrti: u32, jrti: u32, s: PgPtr) -> Result<bool, SiftError> {
        let (_, mut ok, any_nn) = lateral_empty_defaults(unsafe { PgRef::from_raw((s.node()).cast()) })?;
        if ok && any_nn {
            let mut depth = 0i32;
            let mut found = false;
            for k in query_kids((q.node()).cast(), false, 0)? {
                if whole_row_walk(unsafe { PgRef::from_raw(k.cast()) }, lrti, jrti, &mut depth)? {
                    found = true;
                    break;
                }
            }
            ok = !found;
        }
        Ok(ok)
    }

    fn lateral_keys_in_scope(&mut self, left: PgPtr, eqs: PgPtr) -> Result<bool, SiftError> {
        let outer = throwing::outer_varnos(eqs.cast())?;
        let scope = throwing::jointree_relids(left.cast())?;
        bms_is_subset(outer.cast(), scope.cast())
    }

    fn is_on_true_const(&self, quals: PgPtr) -> bool {
        let u = (quals.node()).cast::<c_void>();
        if u.is_null() {
            return true;
        }
        if tag_of(u.cast()) != TAG_CONST {
            return false;
        }
        let k = nodes::constant(u.cast());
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
        let (qu, gu) = (q.cast::<c_void>(), g.cast::<c_void>());
        let mut j = (join_expr.node()).cast::<c_void>();
        let g0 = nodes::query(gu.cast());
        let g1 = nodes::grouping(gu.cast());
        let g2 = nodes::ordering(gu.cast());
        let (defs, ok, any_nn) = if g1[0] == 0 && g2[2] == 0 && ((g0[0] >> 1) & 1) != 0 {
            lateral_empty_defaults(unsafe { PgRef::from_raw(gu.cast()) })?
        } else {
            (ptr::null_mut(), false, false)
        };
        if j.is_null() {
            let fl = read::from_list(read::query_jointree(qu)).cast::<c_void>();
            let larg = if list_len(fl.cast()) == 2 {
                list_first(fl.cast())?.cast::<c_void>()
            } else {
                make_from_expr(crate::plan::host::pg::delete_last(list_copy(fl.cast())?)?, 0)?.cast()
            };
            j = make_join_expr(
                unsafe { PgRef::from_raw(qu.cast()) },
                0,
                unsafe { PgRef::from_raw(larg.cast()) },
                make_rtr(lrti)?,
            )?
            .cast();
            set::from_list(qu.cast(), list_make1(j.cast())?);
        }
        let j0 = nodes::join(j.cast());
        if g1[0] == 0 && g2[2] == 0 && (j0[0] & 0xFFFF_FFFF) != 1 {
            let jrti = (j0[0] >> 32) as u32;
            let nulled = bms_make_singleton(jrti as i32)?;
            set::join_identity(j.cast(), 1, u64::from(jrti));
            let jrte = rt_fetch(jrti, read::query_rtable(qu).cast())?.cast::<c_void>();
            set::join_type(jrte.cast(), 1);
            add_nulling_relids_impl(qu.cast(), lrti, nulled)?;
            let jt = read::query_jointree(qu).cast::<PgNode>();
            j = (find_join_for_rti(self, PgPtr::new(jt), lrti).node()).cast();
        }
        let orig_tl = read::query_target_list(gu).cast::<c_void>();
        let orig_len = list_len(orig_tl.cast());
        let saved_tl = if ok && any_nn { list_copy(orig_tl.cast())? } else { ptr::null_mut() };
        let lrte = rt_fetch(lrti, read::query_rtable(qu).cast())?.cast::<c_void>();
        let (query_ref, rte_ref, eq_list, rest_list) = unsafe {
            (
                PgRef::from_raw(gu.cast()),
                PgRef::from_raw(lrte.cast()),
                PgListRef::from_raw(eqs.cast()),
                PgListRef::from_raw(rest.cast()),
            )
        };
        let on = group_by_ties(query_ref, rte_ref, lrti, eq_list, rest_list, true)?;
        set::join_quals(j.cast(), make_ands_explicit(on)?);
        if ok && any_nn {
            let te = list_nth((read::query_target_list(gu)).cast(), orig_len)?.cast::<c_void>();
            let pres_key = crate::pg::node_ptr(throwing::var_from_entry(u64::from(lrti), te.cast())?);
            let mut depth = 0i32;
            let flags = QTW_DONT_COPY_QUERY | QTW_IGNORE_CTE_SUBQUERIES;
            let kids = query_kids(qu.cast(), true, flags)?;
            let mut nkids = Vec::with_capacity(kids.len());
            let (defaults, targets, key) = unsafe {
                (
                    PgListRef::from_raw(defs.cast()),
                    PgListRef::from_raw(saved_tl.cast()),
                    PgRef::from_raw(pres_key.cast()),
                )
            };
            for k in kids {
                let child = unsafe { PgRef::from_raw(k.cast()) };
                nkids.push(wrap_lateral_mut(child, lrti, defaults, targets, key, &mut depth)?);
            }
            let _ = query_replace_kids(qu.cast(), &nkids, flags)?;
        }
        Ok(())
    }

    fn run_decorrelate_level_pass(&mut self, q: PgPtr, is_flat: bool) -> Result<bool, SiftError> {
        let qu = q.cast::<c_void>();
        let Some(query) = (unsafe { PgRef::from_raw(qu.cast()) }) else { return Ok(false) };
        let mut d = DecorState { q: query, changed: false, here: true, in_where: false, done: Vec::new() };
        let ge_ptr = unsafe { group_exprs_ptr(qu.cast()) };
        if !ge_ptr.is_null() {
            // SAFETY: `ge_ptr` points to `rte->groupexprs` (`List *`).
            let ge_val = unsafe { (*ge_ptr).cast::<c_void>() };
            let nge = crate::pg::node_ptr(decor_mutator(unsafe { PgRef::from_raw(ge_val.cast()) }, &mut d)?);
            // SAFETY: writable `List *` field on `RTE_GROUP`.
            unsafe { *ge_ptr = nge.cast() };
        }
        let gclause = read::query_group_clause(qu).cast::<c_void>();
        for te in list_to_vec(read::query_target_list(qu))? {
            let sref = nodes::target_entry(te)[2] as u32;
            if !throwing::group_clause(u64::from(sref), gclause.cast())?.is_null() {
                d.here = true;
                let ne = decor_mutator(
                    unsafe { PgRef::from_raw((read::tle_expr(crate::pg::node_ptr(te))).cast()) },
                    &mut d,
                )?;
                set::target_expr(crate::pg::node_ptr(te), ne);
            }
        }
        d.in_where = true;
        d.here = true;
        let jt = read::query_jointree(qu);
        let nq = decor_mutator(unsafe { PgRef::from_raw((read::from_quals(jt)).cast()) }, &mut d)?;
        set::query_quals(qu.cast(), nq);
        d.in_where = false;
        d.here = false;
        let nh = decor_mutator(unsafe { PgRef::from_raw((read::query_having_qual(qu)).cast()) }, &mut d)?;
        set::having((qu) as usize as u64, nh);
        d.here = is_flat;
        let ntl = crate::pg::node_ptr(decor_mutator(
            unsafe { PgRef::from_raw((read::query_target_list(qu)).cast()) },
            &mut d,
        )?);
        set::target_list(qu.cast(), ntl);
        Ok(d.changed)
    }
    fn count_nonjunk_tlist(&self, tlist: PgPtr) -> usize {
        throwing::nonjunk_count(tlist.cast()).map_or(0, |o| o[0] as usize)
    }
    fn node_may_raise(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        Ok(safety::node_may_raise_impl(n.cast())?)
    }
    fn contain_vars_lvl1(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        Ok(throwing::vars_at_level((n.node()).cast(), 1)? != 0)
    }
    fn topk_limit(&mut self, s: PgPtr) -> Result<i32, SiftError> {
        Ok(topk_limit_impl(s.cast())?.0)
    }
    fn rel_scannable(&mut self, relid: u32) -> Result<bool, SiftError> {
        Ok(keys_src::rel_scannable_impl(relid)?)
    }
}

// ---- Rust-callable helpers + C-ABI entrypoints ----

pub fn run_key_eq(c: u64) -> Result<(bool, *mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut host = PlIrHost;
    Ok(match run_key_equality(&mut host, pg_ptr(c))? {
        Some((i, o)) => (true, i.cast(), o.cast()),
        None => (false, ptr::null_mut(), ptr::null_mut()),
    })
}

pub fn run_one_table_fn(s: *mut PgNode) -> Result<bool, SiftError> {
    let mut host = PlIrHost;
    run_one_table(&mut host, PgPtr::new(s))
}

pub fn run_split_ties_fn(s: *mut PgNode) -> Result<(bool, *mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut host = PlIrHost;
    Ok(match run_split_ties(&mut host, PgPtr::new(s))? {
        Some((e, r)) => (true, e.cast(), r.cast()),
        None => (false, ptr::null_mut(), ptr::null_mut()),
    })
}

pub unsafe extern "C" fn sift_agg_one_table(s: *const c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || run_one_table_fn(s as *mut sift_abi::PgNode)) }
}

pub fn sift_agg_flat_decorrelate(q: *mut c_void) -> Result<bool, sift_host::SiftError> {
    let mut host = PlIrHost;
    run_flat_decorrelate(&mut host, PgPtr::new(q), |h, rte| h.rte_info(rte).relid)
}
