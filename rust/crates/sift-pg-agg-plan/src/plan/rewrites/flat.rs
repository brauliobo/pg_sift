//! Rust implementations of `flat_rewrite` (`FlatRewriteHost`) and
//! `union_collapse` (`UnionCollapseHost`), replacing
//! `src/host_pg/agg_plan_pl_flat_rewrite.c` and
//! `src/host_pg/agg_plan_pl_union_collapse.c`.

#![cfg(feature = "host-pg")]

use crate::ile::keys_src;
use crate::ile::safety_pred;
use crate::plan::cte::leaf;
use crate::plan::cte::tree;
use crate::plan::host::invoke;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::throwing;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;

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
use crate::plan::consts::PG_CATALOG_NAMESPACE;
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;
use crate::plan::order::latest::{sift_agg_grouped_topk, sift_agg_topk_limit};

pub use crate::plan::bridge::ir::PlIrHost;
pub use crate::plan::bridge::ir::cstr_str;
pub use crate::plan::bridge::ir::pg_ptr;
pub use crate::plan::bridge::ir::ptr_u;

// ---- Flat rewrite helpers ----

fn agg_empty_kind_rs(a: *mut sift_abi::PgNode) -> Result<u8, SiftError> {
    let a0 = nodes::aggregate(a);
    let a1 = nodes::aggregate_options(a);
    let fnoid = a0[0] as u32;
    let fi = catalog::function_info(u64::from(fnoid))?;
    let nm = cstr_str(fi.0);
    let is_pg_cat = fi.1 as u32 == PG_CATALOG_NAMESPACE;
    let lvl = a1[3] as u16 as u32;
    let is_norm = ((a1[3] >> 16) & 1) == 0;
    let has_lvl1 = throwing::vars_at_level(a, 1)? != 0;
    Ok(
        match classify_agg_empty(&nm, is_pg_cat, lvl, is_norm, has_lvl1) {
            AggEmptyKind::Other => 0,
            AggEmptyKind::NullOnEmpty => 1,
            AggEmptyKind::CountZero => 2,
        },
    )
}

fn empty_agg_mutator(n: *mut sift_abi::PgNode, ok: &mut bool) -> Result<u64, SiftError> {
    if n.is_null() || !*ok {
        return Ok(0);
    }
    tree::mutate_expr(n, &mut |x| {
        if !*ok {
            return Ok(Some(0));
        }
        if tag_of(x as usize as *mut sift_abi::PgNode) == TAG_AGGREF {
            let k = agg_empty_kind_rs(x as usize as *mut sift_abi::PgNode)?;
            if k == 1 {
                let a0 = nodes::aggregate(x as usize as *mut sift_abi::PgNode);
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

fn lateral_empty_defaults(
    s: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, bool, bool), SiftError> {
    let mut defs = ptr::null_mut::<sift_abi::PgNode>();
    let mut ok = true;
    let mut any_nonnull = false;
    for &te in leaf::p_list_slice(read::query_target_list(s).cast::<c_void>().cast()) {
        let t = nodes::target_entry(te);
        if (t[2] >> 32) != 0 {
            defs = lappend(defs.cast(), 0)?.cast();
            continue;
        }
        let rep = empty_agg_mutator(
            copy_object(t[0] as usize as *mut sift_abi::PgNode)? as usize as *mut sift_abi::PgNode,
            &mut ok,
        )? as usize as *mut sift_abi::PgNode;
        if !ok {
            return Ok((ptr::null_mut::<sift_abi::PgNode>().cast(), false, false));
        }
        let c = throwing::eval_const(ptr::null_mut::<sift_abi::PgNode>(), rep)?;
        if tag_of(c) != TAG_CONST {
            return Ok((ptr::null_mut::<sift_abi::PgNode>().cast(), false, false));
        }
        let isnull = ((nodes::constant(c)[2] >> 32) & 1) != 0;
        defs = (lappend(defs.cast(), if isnull { 0 } else { c as usize as u64 })?).cast();
        any_nonnull |= !isnull;
    }
    Ok((defs.cast(), true, any_nonnull))
}

fn whole_row_walk(
    n: *mut sift_abi::PgNode,
    rti: u32,
    jrti: u32,
    depth: &mut i32,
) -> Result<bool, SiftError> {
    if n.is_null() {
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
            if whole_row_walk(k as usize as *mut sift_abi::PgNode, rti, jrti, depth)? {
                found = true;
                break;
            }
        }
        *depth -= 1;
        return Ok(found);
    }
    for k in expr_kids(n, false)? {
        if whole_row_walk(k as usize as *mut sift_abi::PgNode, rti, jrti, depth)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn make_join_expr(
    q: *mut sift_abi::PgNode,
    jtype_code: u64,
    larg: *mut sift_abi::PgNode,
    rarg: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let jrte = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
    let j = crate::plan::host::pg::make_or_copy(5, ptr::null_mut())?;
    set::rte_kind(jrte, 3);
    set::join_type(jrte, jtype_code);
    set::eref(jrte, make_alias(b"unnamed_join", ptr::null_mut())?);
    set::rte_flags(jrte, 0, 1);
    let rt = lappend(read::query_rtable(q).cast(), jrte as usize as u64)?;
    set::rtable(q, rt);
    set::join_identity(j, jtype_code, list_len(rt) as u64);
    set::join_args(j, larg as usize as u64, rarg);
    Ok(j)
}

use crate::plan::bridge::pg::make_case_when_node as make_case_when_expr;

fn coalesce_const(e: u64, def: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let ce = crate::plan::host::pg::make_or_copy(13, ptr::null_mut())?;
    let k = nodes::constant(def);
    set::coalesce_type(ce, k[0], k[2] & 0xFFFF_FFFF);
    set::coalesce_args(ce, list_make2(e, copy_object(def)?)?);
    Ok(ce as usize as u64)
}

fn group_by_ties(
    g: *mut sift_abi::PgNode,
    rte: *mut sift_abi::PgNode,
    rti: u32,
    eqs: *mut sift_abi::PgNode,
    rest: *mut sift_abi::PgNode,
    group: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut names = ptr::null_mut::<sift_abi::PgNode>();
    let mut on = ptr::null_mut::<sift_abi::PgNode>();
    let mut junk = ptr::null_mut::<sift_abi::PgNode>();
    let mut unique = false;
    let k = invoke::int_ptr_ptr(
        sift_agg_topk_limit as *mut sift_abi::PgNode,
        g,
        (&raw mut unique).cast(),
    )? as i64 as i32;
    if k > 0 {
        let mut out_tl = ptr::null_mut::<sift_abi::PgNode>();
        for &te in leaf::p_list_slice(read::query_target_list(g).cast::<c_void>().cast()) {
            if (nodes::target_entry(te)[2] >> 32) != 0 {
                junk = lappend(junk.cast(), te)?.cast();
            } else {
                out_tl = lappend(out_tl.cast(), te)?.cast();
            }
        }
        set::target_list(g, out_tl.cast());
    }
    set::query_quals(g, make_ands_explicit(rest)?);
    for &eq in leaf::p_list_slice(eqs) {
        let (_, inv, _) = run_key_eq(eq)?;
        let mut tl = read::query_target_list(g);
        let resno = list_len(tl.cast()) + 1;
        let eo = nodes::operator(eq as usize as *mut sift_abi::PgNode);
        let a0 = list_nth(eo[3] as usize as *mut sift_abi::PgNode, 0)?.cast::<c_void>();
        let a1 = list_nth(eo[3] as usize as *mut sift_abi::PgNode, 1)?.cast::<c_void>();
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
        on = (lappend(
            on.cast(),
            make_opclause(eo[0] as u32, BOOLOID, l, r, (eo[2] >> 32) as u32)?,
        )?)
        .cast();
    }
    for &te in leaf::p_list_slice(read::query_target_list(g).cast::<c_void>().cast()) {
        let t = nodes::target_entry(te);
        let nm = if t[3] != 0 {
            t[3] as usize as *mut sift_abi::PgNode
        } else {
            pstrdup_bytes(format!("c{}", t[1] as i64).as_bytes())?
        };
        names = lappend(names.cast(), throwing::make_string(nm)?)?.cast();
    }
    if k > 0 {
        let mut tl = read::query_target_list(g).cast::<c_void>();
        for &te in leaf::p_list_slice(junk.cast()) {
            let rn = (list_len(tl.cast()) + 1) as i16;
            let sref = nodes::target_entry(te)[2] as u32;
            set::target_position(te, rn as i64 as u64, u64::from(sref));
            tl = lappend(tl.cast(), te)?.cast();
        }
        set::target_list(g, tl.cast());
    }
    let sub = if k > 0 {
        invoke::ptr_ptr_i32_bool(
            sift_agg_grouped_topk as *mut sift_abi::PgNode,
            g,
            k as i64 as u64,
            u64::from(unique),
        )?
    } else {
        g
    };
    set::rte_kind(rte, 2);
    set::subquery(rte, sub);
    set::rte_flags(rte, 0, 1);
    let aname = nodes::rte_source(rte)[2] as usize as *mut sift_abi::PgNode;
    let eref = if !aname.is_null() {
        throwing::make_alias(aname, names.cast())?
    } else {
        make_alias(b"sift_decor", names.cast())?
    };
    set::eref(rte, eref);
    Ok(on.cast())
}

fn lookup_col_mut(
    n: *mut sift_abi::PgNode,
    vars: *mut sift_abi::PgNode,
    rti: u32,
    nulled: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    if tag_of(n) == TAG_VAR {
        let mut at = 0i32;
        while !pg_equal(list_nth(vars, at)?.cast(), n)? {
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
        nkids.push(lookup_col_mut(
            k as usize as *mut sift_abi::PgNode,
            vars,
            rti,
            nulled,
        )?);
    }
    expr_replace_kids(n, &nkids)
}

struct DecorState {
    q: *mut sift_abi::PgNode,
    changed: bool,
    here: bool,
    in_where: bool,
    done: Vec<(*mut sift_abi::PgNode, *mut sift_abi::PgNode)>,
}

fn decor_mutator(n: *mut PgNode, d: &mut DecorState) -> Result<u64, SiftError> {
    if n.is_null() || tag_of((n).cast()) == TAG_QUERY {
        return Ok((n) as usize as u64);
    }
    let t = tag_of((n).cast());
    if t == TAG_SUBLINK {
        for &(orig, rep) in &d.done {
            if pg_equal((n).cast(), orig)? {
                return copy_object(rep);
            }
        }
        let slt = nodes::sublink(n.cast())[0];
        if d.here && !(d.in_where && slt == 0) {
            let mut host = PlIrHost;
            if let Some((kind, eqs, rest)) = run_decor_subselect(&mut host, PgPtr::new(n))? {
                let lookup = kind == SubselectDecorKind::UniqueLookup;
                let zero = kind == SubselectDecorKind::CountZeroAgg;
                let q = d.q;
                let g = read::sublink_select(n);
                let rte = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
                let rti = (list_len(read::query_rtable(q).cast()) + 1) as u32;
                let e = if lookup {
                    (read::tle_expr(
                        list_nth((read::query_target_list(g)).cast(), 0)?.cast::<c_void>(),
                    ))
                    .cast::<c_void>()
                } else {
                    ptr::null_mut()
                };
                let orig_copy = copy_object((n).cast())? as usize as *mut sift_abi::PgNode;
                if slt == 0 {
                    set::target_list(g.cast(), ptr::null_mut());
                }
                let mut vars = ptr::null_mut::<sift_abi::PgNode>();
                if lookup {
                    let pvc = throwing::var_clause(read::query_target_list(g).cast(), 0)?;
                    for &v in leaf::p_list_slice(pvc) {
                        if !list_member(vars.cast(), v as usize as *mut sift_abi::PgNode)? {
                            vars = lappend(vars.cast(), v)?.cast();
                        }
                    }
                    let mut ntl = ptr::null_mut::<sift_abi::PgList>();
                    for v in list_to_vec(vars.cast())? {
                        let nm =
                            pstrdup_bytes(format!("c{}", list_len(ntl.cast()) + 1).as_bytes())?;
                        tlist_add(
                            &mut ntl,
                            copy_object(v as usize as *mut sift_abi::PgNode)?,
                            nm,
                            false,
                        )?;
                    }
                    set::target_list(g.cast(), ntl.cast());
                }
                set::alias(rte, make_alias(b"sift_decor", ptr::null_mut())?);
                let rt = lappend(read::query_rtable(q).cast(), rte as usize as u64)?;
                set::rtable(q, rt);
                let fl = read::from_list(read::query_jointree(q)).cast::<c_void>();
                let larg = if list_len(fl.cast()) == 1 {
                    list_nth(fl.cast(), 0)?.cast::<c_void>()
                } else {
                    make_from_expr(fl.cast(), 0)?.cast()
                };
                let j = make_join_expr(q, 1, larg.cast(), make_rtr(rti)?)?;
                let on =
                    group_by_ties(g.cast(), rte, rti, eqs.raw.cast(), rest.raw.cast(), !lookup)?;
                set::join_quals(j, make_ands_explicit(on)?);
                set::from_list(q, list_make1(j)?);
                let jrti = (nodes::join(j)[0] >> 32) as i32;
                let nulled = bms_make_singleton(jrti)?;
                let col_te = list_nth((read::query_target_list(g)).cast(), list_len(vars.cast()))?
                    .cast::<c_void>();
                let col = throwing::var_from_entry(u64::from(rti), col_te.cast())?;
                set::var_nulling(col, nulled);
                d.changed = true;
                let res = if lookup {
                    let lr = lookup_col_mut(e.cast(), vars.cast(), rti, nulled)?;
                    if tag_of(lr as usize as *mut sift_abi::PgNode) == TAG_VAR {
                        lr
                    } else {
                        let (et, etm, ec) = expr_type_mod_coll(e.cast())?;
                        make_case_when_expr(
                            make_null_test(col, true, -1)?,
                            lr,
                            make_null_const(et, etm, ec)?,
                            et,
                            ec,
                        )?
                    }
                } else if zero {
                    coalesce_const(col, make_int8_const(0)? as usize as *mut sift_abi::PgNode)?
                } else if slt == 0 {
                    make_null_test(col, true, -1)?
                } else {
                    col
                };
                d.done
                    .push((orig_copy, res as usize as *mut sift_abi::PgNode));
                return Ok(res);
            }
        }
    }
    let saved = d.here;
    d.here |= t == TAG_AGGREF;
    let kids = expr_kids((n).cast(), true)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(decor_mutator(k as usize as *mut PgNode, d)?);
    }
    d.here = saved;
    expr_replace_kids((n).cast(), &nkids)
}

fn wrap_lateral_mut(
    n: *mut sift_abi::PgNode,
    lrti: u32,
    defs: *mut sift_abi::PgNode,
    tlist: *mut sift_abi::PgNode,
    pres_key: *mut sift_abi::PgNode,
    depth: &mut i32,
) -> Result<u64, SiftError> {
    if n.is_null() {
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
            let def = list_nth(defs, i32::from(att) - 1)?.cast::<c_void>();
            let is_cnt = if !def.is_null() {
                let te = list_nth(tlist, i32::from(att) - 1)?.cast::<c_void>();
                let te_e = (read::tle_expr(te)).cast::<c_void>();
                tag_of(te_e.cast()) == TAG_AGGREF && agg_empty_kind_rs(te_e.cast())? == 2
            } else {
                false
            };
            match choose_lateral_wrap(!def.is_null(), is_cnt) {
                LateralWrapKind::Coalesce => return coalesce_const(copy_object(n)?, def.cast()),
                LateralWrapKind::CaseIsNull => {
                    let kv = copy_object(pres_key)?;
                    let v1 = nodes::var_source(n);
                    set::var_level(
                        kv as usize as *mut sift_abi::PgNode,
                        v0[2] & 0xFFFF_FFFF,
                        (-1i64) as u64,
                    );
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
        let mut wrap = |kid: u64| {
            wrap_lateral_mut(
                kid as usize as *mut sift_abi::PgNode,
                lrti,
                defs,
                tlist,
                pres_key,
                depth,
            )
        };
        let nkids = expr_kids(n, true)?
            .into_iter()
            .map(&mut wrap)
            .collect::<Result<Vec<_>, _>>()?;
        return expr_replace_kids(n, &nkids);
    }
    *depth += 1;
    let kids = query_kids(n, true, 0)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(wrap_lateral_mut(
            k as usize as *mut sift_abi::PgNode,
            lrti,
            defs,
            tlist,
            pres_key,
            depth,
        )?);
    }
    *depth -= 1;
    query_replace_kids(n, &nkids, 0)
}

impl FlatRewriteHost for PlIrHost {
    fn node_may_raise(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        Ok(safety_pred::node_may_raise_impl(
            n.raw.cast::<c_void>().cast(),
        )?)
    }

    fn contain_vars_lvl1(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        Ok(throwing::vars_at_level((n.raw).cast(), 1)? != 0)
    }

    fn inspect_key_eq(&mut self, c: PgPtr) -> Result<(KeyEqInput, PgPtr, PgPtr), SiftError> {
        let u = (c.raw).cast::<c_void>();
        let mut inp = KeyEqInput::default();
        let (mut lv, mut rv) = (
            ptr::null_mut::<sift_abi::PgNode>(),
            ptr::null_mut::<sift_abi::PgNode>(),
        );
        if tag_of(u.cast()) == TAG_OPER_EXPR {
            let eo = nodes::operator(u.cast());
            if list_len(eo[3] as usize as *mut sift_abi::PgNode) == 2 {
                let l = list_nth(eo[3] as usize as *mut sift_abi::PgNode, 0)?.cast::<c_void>();
                let r = list_nth(eo[3] as usize as *mut sift_abi::PgNode, 1)?.cast::<c_void>();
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
        let jt = read::query_jointree(q.raw);
        let ql = make_ands_implicit(read::from_quals(jt).cast())?;
        Ok(list_to_vec(ql.cast())?.into_iter().map(pg_ptr).collect())
    }

    fn sublink_kind_and_sub(&self, sl: PgPtr) -> (bool, bool, PgPtr) {
        let s = nodes::sublink(sl.raw.cast());
        (s[0] == 3, s[0] == 0, pg_ptr(s[2]))
    }

    fn topk_limit(&mut self, s: PgPtr) -> Result<i32, SiftError> {
        Ok(invoke::int_ptr_ptr(
            sift_agg_topk_limit as *mut sift_abi::PgNode,
            s.raw.cast(),
            ptr::null_mut(),
        )? as i64 as i32)
    }

    fn count_nonjunk_tlist(&self, tlist: PgPtr) -> usize {
        throwing::nonjunk_count(tlist.raw.cast()).map_or(0, |o| o[0] as usize)
    }

    fn rel_scannable(&mut self, relid: u32) -> Result<bool, SiftError> {
        Ok(keys_src::rel_scannable_impl(relid)?)
    }

    fn unique_lookup_ok(&mut self, s: PgPtr, eqs: PgPtr) -> Result<bool, SiftError> {
        let su = s.raw.cast::<c_void>();
        let q0 = nodes::query(su.cast());
        if ((q0[0] >> 1) & 1) != 0
            || throwing::vars_at_level(q0[3] as usize as *mut sift_abi::PgNode, 1)? != 0
        {
            return Ok(false);
        }
        let relid =
            nodes::rte(rt_fetch(1, q0[1] as usize as *mut sift_abi::PgNode)?.cast())[1] as u32;
        let rk = catalog::relation_name(u64::from(relid))?.1 as u8;
        let has_sub = catalog::attribute_type(u64::from(relid), 0)?.1 != 0;
        if rk != RELKIND_RELATION || has_sub {
            return Ok(false);
        }
        let eq_vec = list_to_vec(eqs.raw.cast())?;
        let mut keys = Vec::with_capacity(eq_vec.len());
        for eq in eq_vec {
            let (_, inv, _) = run_key_eq(eq)?;
            let eo = nodes::operator(eq as usize as *mut sift_abi::PgNode);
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
        Ok(invoke::bool_u32_u32_int_int_ptr(
            sift_agg_unique_key as *mut sift_abi::PgNode,
            u64::from(relid),
            1,
            keys.len() as u64,
            0,
            keys.as_ptr().cast_mut().cast(),
        )? != 0)
    }

    fn tlist_empty_agg_kind(&mut self, s: PgPtr) -> Result<(bool, bool), SiftError> {
        let tl = list_to_vec(read::query_target_list(s.raw))?;
        let mut all_null = true;
        for &te in &tl {
            let e = (read::tle_expr(te as usize as *mut sift_abi::PgNode)).cast::<c_void>();
            if tag_of(e.cast()) != TAG_AGGREF || agg_empty_kind_rs(e.cast())? != 1 {
                all_null = false;
            }
        }
        let mut count_zero = false;
        if !all_null && tl.len() == 1 {
            let t = nodes::target_entry(tl[0]);
            count_zero = (t[2] >> 32) == 0
                && tag_of(t[0] as usize as *mut sift_abi::PgNode) == TAG_AGGREF
                && agg_empty_kind_rs(t[0] as usize as *mut sift_abi::PgNode)? == 2;
        }
        Ok((all_null, count_zero))
    }

    fn copy_ungrouped_subquery(&mut self, sub: PgPtr) -> Result<PgPtr, SiftError> {
        let s = copy_object((sub.raw).cast())? as usize as *mut sift_abi::PgNode;
        let q0 = nodes::query(s.cast());
        if ((q0[0] >> 23) & 1) != 0 && list_len(q0[1] as usize as *mut sift_abi::PgNode) == 2 {
            let last_rte = list_nth(q0[1] as usize as *mut sift_abi::PgNode, 1)?.cast::<c_void>();
            if (nodes::rte(last_rte.cast())[0] & 0xFF) == 7 {
                let ntl = ungroup_expr_impl(s.cast(), q0[3] as usize as *mut sift_abi::PgNode)?
                    as usize as *mut sift_abi::PgNode;
                set::target_list(s.cast(), ntl);
                set::rtable(
                    s.cast(),
                    crate::plan::host::pg::delete_last(q0[1] as *mut _)?,
                );
                set::has_group_rte(s.cast(), 0);
            }
        }
        Ok(PgPtr::new(s))
    }

    fn lateral_empty_defaults_ok(
        &mut self,
        q: PgPtr,
        lrti: u32,
        jrti: u32,
        s: PgPtr,
    ) -> Result<bool, SiftError> {
        let (_, mut ok, any_nn) = lateral_empty_defaults(s.raw.cast())?;
        if ok && any_nn {
            let mut depth = 0i32;
            let mut found = false;
            for k in query_kids((q.raw).cast(), false, 0)? {
                if whole_row_walk(k as usize as *mut sift_abi::PgNode, lrti, jrti, &mut depth)? {
                    found = true;
                    break;
                }
            }
            ok = !found;
        }
        Ok(ok)
    }

    fn lateral_keys_in_scope(&mut self, left: PgPtr, eqs: PgPtr) -> Result<bool, SiftError> {
        let outer = throwing::outer_varnos(eqs.raw.cast())?;
        let scope = throwing::jointree_relids(left.raw.cast())?;
        bms_is_subset(outer.cast(), scope.cast())
    }

    fn is_on_true_const(&self, quals: PgPtr) -> bool {
        let u = (quals.raw).cast::<c_void>();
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
        let (qu, gu) = (q.raw.cast::<c_void>(), g.raw.cast::<c_void>());
        let mut j = (join_expr.raw).cast::<c_void>();
        let g0 = nodes::query(gu.cast());
        let g1 = nodes::grouping(gu.cast());
        let g2 = nodes::ordering(gu.cast());
        let (defs, ok, any_nn) = if g1[0] == 0 && g2[2] == 0 && ((g0[0] >> 1) & 1) != 0 {
            lateral_empty_defaults(gu.cast())?
        } else {
            (ptr::null_mut(), false, false)
        };
        if j.is_null() {
            let fl = read::from_list(read::query_jointree(qu)).cast::<c_void>();
            let larg = if list_len(fl.cast()) == 2 {
                list_nth(fl.cast(), 0)?.cast::<c_void>()
            } else {
                make_from_expr(
                    crate::plan::host::pg::delete_last(list_copy(fl.cast())?)?,
                    0,
                )?
                .cast()
            };
            j = make_join_expr(qu.cast(), 0, larg.cast(), make_rtr(lrti)?)?.cast();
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
            j = (find_join_for_rti(self, PgPtr::new(jt), lrti).raw).cast();
        }
        let orig_tl = read::query_target_list(gu).cast::<c_void>();
        let orig_len = list_len(orig_tl.cast());
        let saved_tl = if ok && any_nn {
            list_copy(orig_tl.cast())?
        } else {
            ptr::null_mut::<sift_abi::PgNode>().cast()
        };
        let lrte = rt_fetch(lrti, read::query_rtable(qu).cast())?.cast::<c_void>();
        let on = group_by_ties(
            gu.cast(),
            lrte.cast(),
            lrti,
            eqs.raw.cast(),
            rest.raw.cast(),
            true,
        )?;
        set::join_quals(j.cast(), make_ands_explicit(on)?);
        if ok && any_nn {
            let te = list_nth((read::query_target_list(gu)).cast(), orig_len)?.cast::<c_void>();
            let pres_key = throwing::var_from_entry(u64::from(lrti), te.cast())? as usize
                as *mut sift_abi::PgNode;
            let mut depth = 0i32;
            let flags = QTW_DONT_COPY_QUERY | QTW_IGNORE_CTE_SUBQUERIES;
            let kids = query_kids(qu.cast(), true, flags)?;
            let mut nkids = Vec::with_capacity(kids.len());
            for k in kids {
                nkids.push(wrap_lateral_mut(
                    k as usize as *mut sift_abi::PgNode,
                    lrti,
                    defs,
                    saved_tl,
                    pres_key,
                    &mut depth,
                )?);
            }
            let _ = query_replace_kids(qu.cast(), &nkids, flags)?;
        }
        Ok(())
    }

    fn run_decorrelate_level_pass(&mut self, q: PgPtr, is_flat: bool) -> Result<bool, SiftError> {
        let qu = q.raw.cast::<c_void>();
        let mut d = DecorState {
            q: qu.cast(),
            changed: false,
            here: true,
            in_where: false,
            done: Vec::new(),
        };
        let ge_ptr = unsafe { group_exprs_ptr(qu.cast()) };
        if !ge_ptr.is_null() {
            // SAFETY: `ge_ptr` points to `rte->groupexprs` (`List *`).
            let ge_val = unsafe { (*ge_ptr).cast::<c_void>() };
            let nge = decor_mutator(ge_val.cast(), &mut d)? as usize as *mut sift_abi::PgNode;
            // SAFETY: writable `List *` field on `RTE_GROUP`.
            unsafe { *ge_ptr = nge.cast() };
        }
        let gclause = read::query_group_clause(qu).cast::<c_void>();
        for te in list_to_vec(read::query_target_list(qu))? {
            let sref = nodes::target_entry(te)[2] as u32;
            if !throwing::group_clause(u64::from(sref), gclause.cast())?.is_null() {
                d.here = true;
                let ne =
                    decor_mutator(read::tle_expr(te as usize as *mut sift_abi::PgNode), &mut d)?;
                set::target_expr(te as usize as *mut sift_abi::PgNode, ne);
            }
        }
        d.in_where = true;
        d.here = true;
        let jt = read::query_jointree(qu);
        let nq = decor_mutator(read::from_quals(jt).cast(), &mut d)?;
        set::query_quals(qu.cast(), nq);
        d.in_where = false;
        d.here = false;
        let nh = decor_mutator(read::query_having_qual(qu), &mut d)?;
        set::having((qu) as usize as u64, nh);
        d.here = is_flat;
        let ntl = decor_mutator(read::query_target_list(qu).cast(), &mut d)? as usize
            as *mut sift_abi::PgNode;
        set::target_list(qu.cast(), ntl);
        Ok(d.changed)
    }
}

// ---- Rust-callable helpers + C-ABI entrypoints ----

pub fn run_key_eq(
    c: u64,
) -> Result<(bool, *mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut host = PlIrHost;
    Ok(match run_key_equality(&mut host, pg_ptr(c))? {
        Some((i, o)) => (
            true,
            i.raw.cast::<c_void>().cast(),
            o.raw.cast::<c_void>().cast(),
        ),
        None => (
            false,
            ptr::null_mut::<sift_abi::PgNode>().cast(),
            ptr::null_mut::<sift_abi::PgNode>().cast(),
        ),
    })
}

pub fn run_one_table_fn(s: *mut PgNode) -> Result<bool, SiftError> {
    let mut host = PlIrHost;
    run_one_table(&mut host, PgPtr::new(s))
}

pub fn run_split_ties_fn(
    s: *mut PgNode,
) -> Result<(bool, *mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut host = PlIrHost;
    Ok(match run_split_ties(&mut host, PgPtr::new(s))? {
        Some((e, r)) => (
            true,
            e.raw.cast::<c_void>().cast(),
            r.raw.cast::<c_void>().cast(),
        ),
        None => (
            false,
            ptr::null_mut::<sift_abi::PgNode>().cast(),
            ptr::null_mut::<sift_abi::PgNode>().cast(),
        ),
    })
}

pub unsafe extern "C" fn sift_agg_one_table(s: *const c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || run_one_table_fn(s.cast_mut().cast())) }
}

pub unsafe extern "C" fn sift_agg_flat_decorrelate(q: *mut c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let mut host = PlIrHost;
            run_flat_decorrelate(&mut host, PgPtr::new(q.cast()), |h, rte| {
                h.rte_info(rte).relid
            })
        })
    }
}
