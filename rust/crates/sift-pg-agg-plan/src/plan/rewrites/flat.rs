//! Rust implementations of `flat_rewrite` (`FlatRewriteHost`) and
//! `union_collapse` (`UnionCollapseHost`), replacing
//! `src/host_pg/agg_plan_pl_flat_rewrite.c` and
//! `src/host_pg/agg_plan_pl_union_collapse.c`.

#![cfg(feature = "host-pg")]

use crate::ile::unique_key::UniqueIndexKey;
use crate::ile::{keys_src, safety};
use crate::pg::NodeOpt;
use crate::pg::borrow_node;

use crate::plan::cte::{leaf, tree};
use crate::plan::host::rewrite::{catalog, set, throwing};
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_base::pg::planner::live;
use sift_pg_sys::pg as sys;
use sift_pg_sys::pg::RTEKind;

use sift_abi::pg::{BOOLOID, BTEQUAL_STRATEGY_NUMBER};
use sift_host::SiftError;
use sift_plan_ir::flat_rewrite::{
    AggEmptyKind, KeyEqInput, LateralWrapKind, SubselectDecorKind, choose_lateral_wrap, classify_agg_empty,
};
use sift_plan_ir::flat_rewrite_driver::{
    FlatRewriteHost, find_join_for_rti, run_decor_subselect, run_flat_decorrelate, run_key_equality, run_one_table,
    run_split_ties,
};
use sift_plan_ir::pg_ast::PgAstRead;

use crate::abi::consts::INDEX_MAX_KEYS;
use crate::ile::unique_key::unique_index_on;
use crate::plan::abi::rewrite::{
    QTW_DONT_COPY_QUERY, QTW_IGNORE_CTE_SUBQUERIES, RELKIND_RELATION, REWRITE_TAG_AGGREF as TAG_AGGREF,
    REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_QUERY as TAG_QUERY, REWRITE_TAG_SUBLINK as TAG_SUBLINK,
    REWRITE_TAG_VAR as TAG_VAR, TAG_OPER_EXPR, TYPECACHE_BTREE_OPFAMILY, TYPECACHE_EQ_OPR, TYPECACHE_LT_OPR,
};
use crate::plan::bridge::ast_helpers::{
    add_nulling_relids_impl, add_sort_clause_impl, coll_det, group_entry, ungroup_expr_impl,
};
use crate::plan::bridge::pg::{
    bms_copy, bms_is_subset, bms_make_singleton, copy_object, expr_replace_kids, expr_type_mod_coll, lappend,
    list_concat_copy, list_copy, list_first, list_len, list_make1, list_make2, list_member, list_nth, list_to_vec,
    make_alias, make_ands_explicit, make_ands_implicit, make_from_expr, make_int8_const, make_null_const,
    make_null_test, make_opclause, make_rtr, make_var, pg_equal, pstrdup_bytes, query_kids, query_replace_kids,
    rt_fetch, run_pg, tag_of, tlist_add,
};
use crate::plan::consts::PG_CATALOG_NAMESPACE;
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::order::latest::{grouped_topk_impl, topk_limit_impl};

pub use crate::plan::bridge::ir::{cstr_str, pg_ptr, ptr_u};
use crate::plan::bridge::pg_ast::PgCteHost;

// ---- Flat rewrite helpers ----

fn agg_empty_kind_rs(a: Option<PgRef<'_, sys::Node>>) -> Result<u8, SiftError> {
    let a = a.as_ptr().cast::<sift_abi::PgNode>();

    let a0 = nodes::aggregate(crate::pg::planner_node(&a));
    let a1 = nodes::aggregate_options(crate::pg::planner_node(&a));
    let fnoid = a0[0] as u32;
    let fi = catalog::function_info(u64::from(fnoid))?;
    let nm = cstr_str(fi.0);
    let is_pg_cat = fi.1 as u32 == PG_CATALOG_NAMESPACE;
    let lvl = a1[3] as u16 as u32;
    let is_norm = ((a1[3] >> 16) & 1) == 0;
    let has_lvl1 = crate::plan::host::pg::ast_vars_at_level(a, 1)? != 0;
    Ok(match classify_agg_empty(&nm, is_pg_cat, lvl, is_norm, has_lvl1) {
        AggEmptyKind::Other => 0,
        AggEmptyKind::NullOnEmpty => 1,
        AggEmptyKind::CountZero => 2,
    })
}

fn empty_agg_mutator<'pg>(
    n: Option<PgRef<'pg, sys::Node>>,
    ok: &mut bool,
) -> Result<crate::pg::NodeOpt<'pg>, SiftError> {
    let n = n.as_ptr().cast::<sift_abi::PgNode>();

    if n.is_null() || !*ok {
        return Ok(None);
    }
    tree::mutate_expr(n, &mut |x| {
        if !*ok {
            return Ok(Some(ptr::null_mut()));
        }
        if tag_of(crate::pg::planner_node(&x)) == TAG_AGGREF {
            let k = agg_empty_kind_rs(unsafe { PgRef::from_raw(x.cast()) })?;
            if k == 1 {
                let a0 = nodes::aggregate(crate::pg::planner_node(&x));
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
    .map(|p| unsafe { crate::pg::borrow_node(p) })
}

fn lateral_empty_defaults<'pg>(
    s: Option<PgRef<'pg, sys::Query>>,
) -> Result<(crate::pg::NodeOpt<'pg>, bool, bool), SiftError> {
    let s = s.as_ptr().cast::<sift_abi::PgNode>();

    let mut defs = ptr::null_mut::<PgNode>();
    let mut ok = true;
    let mut any_nonnull = false;
    for &te in leaf::p_list_slice(read::query_target_list(crate::pg::planner_node(&s)).cast()) {
        if read::tle_resjunk(crate::pg::planner_node(&te)) != 0 {
            defs = leaf::p_lappend(defs, ptr::null_mut())?;
            continue;
        }
        let expr = crate::plan::host::pg::ast_copy(read::tle_expr(crate::pg::planner_node(&te)))?;
        let rep = empty_agg_mutator(unsafe { PgRef::from_raw(expr.cast()) }, &mut ok)?;
        if !ok {
            return Ok((None, false, false));
        }
        let c = crate::plan::host::pg::ast_eval_const(rep.as_ptr(), ptr::null_mut::<PgNode>())?;
        if tag_of(crate::pg::planner_node(&c)) != TAG_CONST {
            return Ok((None, false, false));
        }
        let isnull = ((nodes::constant(crate::pg::planner_node(&c))[2] >> 32) & 1) != 0;
        defs = leaf::p_lappend(defs, if isnull { ptr::null_mut() } else { c })?;
        any_nonnull |= !isnull;
    }
    Ok((unsafe { crate::pg::borrow_node(defs) }, true, any_nonnull))
}

fn whole_row_walk(n: Option<PgRef<'_, sys::Node>>, rti: u32, jrti: u32, depth: &mut i32) -> Result<bool, SiftError> {
    let Some(node) = n else { return Ok(false) };
    let n = node.as_ptr().cast::<PgNode>();
    let t = tag_of(crate::pg::planner_node(&n));
    if t == TAG_VAR {
        let v = nodes::var(crate::pg::planner_node(&n));
        let found = (v[2] as u32 as i32) == *depth
            && ((v[0] as u32) == rti || (jrti != 0 && (v[0] as u32) == jrti))
            && (v[1] as i64 as i16) <= 0;
        return Ok(found);
    }
    let nested = i32::from(t == TAG_QUERY);
    *depth += nested;
    let mut found = false;
    for child in super::children(node, false, Some(0))? {
        if whole_row_walk(child, rti, jrti, depth)? {
            found = true;
            break;
        }
    }
    *depth -= nested;
    Ok(found)
}

pub fn make_join_expr<'pg>(
    q: Option<PgRef<'pg, sys::Query>>,
    jtype_code: u64,
    larg: Option<PgRef<'pg, sys::Node>>,
    rarg: u64,
) -> Result<crate::pg::NodeOpt<'pg>, SiftError> {
    let q = q.as_ptr().cast::<sift_abi::PgNode>();
    let larg = larg.as_ptr().cast::<sift_abi::PgNode>();

    let jrte = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
    let j = crate::plan::host::pg::make_or_copy(5, ptr::null_mut())?;
    let jrte_entry = unsafe { live(jrte)? };
    set::rte_kind(jrte_entry, RTEKind::RTE_JOIN);
    set::join_type(jrte_entry, jtype_code);
    set::eref(crate::pg::required_node(&jrte)?, make_alias(b"unnamed_join", None)?);
    set::from_entry(jrte_entry);
    let rt = leaf::p_lappend(read::query_rtable(crate::pg::planner_node(&q)).cast(), jrte.cast())?;
    set::rtable(crate::pg::required_node(&q)?, rt);
    let node = crate::pg::required_node(&j)?;
    set::join_identity(node, jtype_code, list_len(crate::pg::planner_node(&rt)) as u64);
    set::join_args(node, larg as usize as u64, rarg);
    Ok(unsafe { crate::pg::borrow_node(j) })
}

use crate::plan::bridge::pg::make_case_when_node as make_case_when_expr;

fn coalesce_const(e: u64, def: Option<PgRef<'_, sys::Node>>) -> Result<u64, SiftError> {
    let def = def.as_ptr().cast::<sift_abi::PgNode>();

    let ce = crate::plan::host::pg::make_or_copy(13, ptr::null_mut())?;
    let k = nodes::constant(crate::pg::planner_node(&def));
    let node = crate::pg::required_node(&ce)?;
    set::coalesce_type(node, k[0], k[2] & 0xFFFF_FFFF);
    set::coalesce_args(
        node,
        (list_make2(e, copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(def) })?)?).as_ptr(),
    );
    Ok(ce as usize as u64)
}

fn group_by_ties<'pg>(
    g: Option<PgRef<'pg, sys::Query>>,
    rte_entry: PgRef<'pg, sys::RangeTblEntry>,
    rti: u32,
    eqs: PgListRef<'pg, sys::Node>,
    rest: PgListRef<'pg, sys::Node>,
    group: bool,
) -> Result<crate::pg::NodeOpt<'pg>, SiftError> {
    let g = g.as_ptr().cast::<sift_abi::PgNode>();
    let query = crate::pg::planner_node(&g);
    let eqs = eqs.as_ptr().cast::<PgNode>();
    let rest = rest.as_ptr().cast::<PgNode>();

    let mut names = ptr::null_mut::<PgNode>();
    let mut on = ptr::null_mut::<PgNode>();
    let mut junk = ptr::null_mut::<PgNode>();
    let subquery = crate::pg::opt_abi(query);
    let (k, unique_opt) = topk_limit_impl(subquery)?;
    let unique = unique_opt.unwrap_or(false);
    if k > 0 {
        let mut out_tl = ptr::null_mut::<PgNode>();
        for &te in leaf::p_list_slice(read::query_target_list(query).cast()) {
            if read::tle_resjunk(crate::pg::planner_node(&te)) != 0 {
                junk = leaf::p_lappend(junk, te)?;
            } else {
                out_tl = leaf::p_lappend(out_tl, te)?;
            }
        }
        set::target_list(crate::pg::required_node(&g)?, out_tl.cast());
    }
    set::query_quals(
        crate::pg::required_node(&g)?,
        make_ands_explicit(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(rest) })?,
    );
    for &eq in leaf::p_list_slice(eqs) {
        let inv = run_key_eq(unsafe { PgRef::from_raw(eq.cast()) })?.map(|pair| pair.0);
        let mut tl = read::query_target_list(query);
        let resno = list_len(crate::pg::planner_node(&tl.cast())) + 1;
        let eo = nodes::operator(crate::pg::planner_operator(&eq));
        let a0 = list_first(crate::pg::planner_list(&crate::pg::node_ptr(eo[3]))).as_ptr().cast::<c_void>();
        let a1 = list_nth(crate::pg::planner_list(&crate::pg::node_ptr(eo[3])), 1).as_ptr().cast::<c_void>();
        let inner_left = crate::plan::host::pg::ast_strip_relabel(a0.cast()) == crate::pg::opt_abi(inv).as_ptr();
        let inner = if inner_left { a0 } else { a1 };
        let outer = copy_object(if inner_left {
            unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(a1.cast()) }
        } else {
            unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(a0.cast()) }
        })?;
        let _ = crate::plan::host::pg::ast_increment_levels(crate::pg::node_ptr(outer), ((-1i64) as u64) as i64, 1)?;
        let nm = pstrdup_bytes(format!("k{resno}").as_bytes())?;
        let mut tlist = unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(tl.cast()) };
        let key = tlist_add(
            &mut tlist,
            copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(inner.cast()) })?,
            nm,
            false,
        )?;
        tl = tlist.as_ptr().cast();
        set::target_list(crate::pg::required_node(&g)?, tl.cast());
        if group {
            let gc = lappend(
                unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(read::query_group_clause(query).cast()) },
                add_sort_clause_impl(
                    key,
                    unsafe {
                        sift_pg_base::pg::borrow::PgListRef::from_raw(list_concat_copy(tl.cast(), junk.cast())?.cast())
                    },
                    true,
                )?,
            )?;
            set::group_clause(crate::pg::required_node(&g)?, (gc).as_ptr());
        }
        let v = throwing::var_from_entry(u64::from(rti), (key).as_ptr())?;
        let (l, r) = if inner_left { (v, outer) } else { (outer, v) };
        on = (lappend(
            unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(on.cast()) },
            make_opclause(eo[0] as u32, BOOLOID, l, r, (eo[2] >> 32) as u32)?,
        )?)
        .as_ptr()
        .cast();
    }
    for &te in leaf::p_list_slice(read::query_target_list(query).cast()) {
        let name = read::tle_resname(crate::pg::planner_node(&te));
        let nm = if !name.is_null() {
            name.cast()
        } else {
            (pstrdup_bytes(format!("c{}", read::tle_resno(crate::pg::planner_node(&te)) as i64).as_bytes())?).as_ptr()
        };
        names = lappend(
            unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(names.cast()) },
            throwing::make_string(nm)?,
        )?
        .as_ptr()
        .cast();
    }
    if k > 0 {
        let mut tl = read::query_target_list(query).cast::<c_void>();
        for &te in leaf::p_list_slice(junk.cast()) {
            let rn = (list_len(crate::pg::planner_node(&tl.cast())) + 1) as i16;
            let sref = read::tle_sortgroupref(crate::pg::planner_node(&te)) as u32;
            set::target_position(te as usize as u64, rn as i64 as u64, u64::from(sref));
            tl = leaf::p_lappend(tl.cast(), te)?.cast();
        }
        set::target_list(crate::pg::required_node(&g)?, tl.cast());
    }
    let sub =
        if k > 0 { grouped_topk_impl(subquery, k, unique)?.map_or(core::ptr::null_mut(), PgRef::as_ptr) } else { g };
    set::rte_kind(rte_entry, RTEKind::RTE_SUBQUERY);
    set::subquery(rte_entry, sub);
    set::from_entry(rte_entry);
    let aname = crate::pg::node_ptr(nodes::rte_source(Some(rte_entry))[2]);
    let eref = if !aname.is_null() {
        throwing::make_alias(aname, names.cast())?
    } else {
        make_alias(b"sift_decor", unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(names.cast()) })?
    };
    set::eref(rte_entry, eref);
    Ok(unsafe { crate::pg::borrow_node(on) })
}

fn lookup_col_mut(
    n: Option<PgRef<'_, sys::Node>>,
    vars: PgListRef<'_, sift_pg_sys::pg::Node>,
    rti: u32,
    nulled: PgSet<'_>,
) -> Result<u64, SiftError> {
    let Some(node) = n else { return Ok(0) };
    let n = node.as_ptr().cast::<PgNode>();
    if tag_of(crate::pg::planner_node(&n)) == TAG_VAR {
        let mut at = 0i32;
        for (idx, v) in vars.iter().flatten().enumerate() {
            if pg_equal(crate::pg::planner_node(&v.as_ptr().cast()), crate::pg::planner_node(&n))? {
                at = idx as i32;
                break;
            }
        }
        let v0 = nodes::var(crate::pg::planner_node(&n));
        let v1 = nodes::var_source(crate::pg::planner_node(&n));
        let r = make_var(rti, (at + 1) as i16, (v0[2] >> 32) as u32, v1[0] as i64 as i32, v0[3] as u32, 0)?;
        set::var_nulling(r, nulled.as_ptr().cast());
        return Ok(r);
    }
    let kids = super::children(node, true, None)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(lookup_col_mut(k, vars, rti, nulled)?);
    }
    expr_replace_kids(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(n) }, &mut nkids)
}

struct DecorState<'a> {
    q: PgRef<'a, sys::Query>,
    changed: bool,
    here: bool,
    in_where: bool,
    done: Vec<(PgRef<'a, sys::Node>, PgRef<'a, sys::Node>)>,
}

fn decor_mutator(n: Option<PgRef<'_, sys::Node>>, d: &mut DecorState<'_>) -> Result<u64, SiftError> {
    let Some(node) = n else { return Ok(0) };
    let n = node.as_ptr().cast::<PgNode>();
    if tag_of(crate::pg::planner_node(&(n).cast())) == TAG_QUERY {
        return Ok((n) as usize as u64);
    }
    let t = tag_of(crate::pg::planner_node(&(n).cast()));
    if t == TAG_SUBLINK {
        for &(orig, rep) in &d.done {
            if pg_equal(crate::pg::planner_node(&n.cast()), crate::pg::planner_node(&orig.as_ptr().cast()))? {
                return copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(rep.as_ptr().cast()) });
            }
        }
        let slt = nodes::sublink(crate::pg::planner_node(&n))[0];
        if d.here && !(d.in_where && slt == 0) {
            let mut host = PgCteHost::default();
            if let Some((kind, eqs, rest)) = run_decor_subselect(&mut host, unsafe { borrow_node(n) })? {
                let lookup = kind == SubselectDecorKind::UniqueLookup;
                let zero = kind == SubselectDecorKind::CountZeroAgg;
                let q = d.q.as_ptr().cast::<PgNode>();
                let g = read::sublink_select(crate::pg::planner_node(&n));
                let rte = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
                let rti = (list_len(crate::pg::planner_node(&read::query_rtable(crate::pg::planner_node(&q)).cast()))
                    + 1) as u32;
                let e = if lookup {
                    (read::tle_expr(crate::pg::planner_node(
                        &list_first(crate::pg::planner_list(
                            &(read::query_target_list(crate::pg::planner_node(&g.cast()))).cast(),
                        ))
                        .as_ptr()
                        .cast::<sift_abi::PgList>()
                        .cast::<c_void>()
                        .cast(),
                    )))
                    .cast::<c_void>()
                } else {
                    ptr::null_mut()
                };
                let orig_copy =
                    crate::pg::node_ptr(copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw((n).cast()) })?);
                if slt == 0 {
                    set::target_list(crate::pg::required_node(&g.cast())?, ptr::null_mut());
                }
                let mut vars = ptr::null_mut::<PgNode>();
                if lookup {
                    let pvc = crate::plan::host::pg::ast_var_clause(
                        read::query_target_list(crate::pg::planner_node(&g.cast())).cast(),
                        0,
                    )?;
                    for &v in leaf::p_list_slice(pvc) {
                        if !list_member(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(vars.cast()) }, unsafe {
                            sift_pg_base::pg::borrow::PgRef::from_raw(v)
                        })? {
                            vars = leaf::p_lappend(vars, v)?;
                        }
                    }
                    let mut ntl = ptr::null_mut::<sift_abi::PgList>();
                    for v in list_to_vec(unsafe {
                        sift_pg_base::pg::borrow::PgListRef::from_raw((vars.cast::<sift_abi::PgList>()).cast())
                    })? {
                        let nm = pstrdup_bytes(
                            format!("c{}", list_len(crate::pg::planner_node(&ntl.cast())) + 1).as_bytes(),
                        )?;
                        let mut nlist = unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(ntl.cast()) };
                        tlist_add(
                            &mut nlist,
                            copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(v)) })?,
                            nm,
                            false,
                        )?;
                        ntl = nlist.as_ptr().cast();
                    }
                    set::target_list(crate::pg::required_node(&g.cast())?, ntl.cast());
                }
                set::alias(crate::pg::required_node(&rte)?, make_alias(b"sift_decor", None)?);
                let rt = leaf::p_lappend(read::query_rtable(crate::pg::planner_node(&q)).cast(), rte.cast())?;
                set::rtable(crate::pg::required_node(&q)?, rt);
                let fl =
                    read::from_list(crate::pg::planner_node(&read::query_jointree(crate::pg::planner_node(&q)).cast()))
                        .cast::<c_void>();
                let larg = if list_len(crate::pg::planner_node(&fl.cast())) == 1 {
                    list_first(crate::pg::planner_list(&fl.cast())).as_ptr().cast::<c_void>()
                } else {
                    make_from_expr(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(fl.cast()) }, 0)?.as_ptr().cast()
                };
                let j = make_join_expr(Some(d.q), 1, unsafe { PgRef::from_raw(larg.cast()) }, make_rtr(rti)?)?;
                let (g_ref, rte_ref, eq_list, rest_list) = unsafe {
                    (
                        PgRef::from_raw(g.cast()),
                        live(rte)?,
                        PgListRef::from_raw(eqs.as_ptr().cast()),
                        PgListRef::from_raw(rest.as_ptr().cast()),
                    )
                };
                let on = group_by_ties(g_ref, rte_ref, rti, eq_list, rest_list, !lookup)?;
                set::join_quals(crate::pg::required_node(&j.as_ptr())?, make_ands_explicit(on)?);
                set::from_list(crate::pg::required_node(&q)?, list_make1(j.as_ptr())?);
                let jrti = (nodes::join(crate::pg::planner_node(&j.as_ptr()))[0] >> 32) as i32;
                let nulled = bms_make_singleton(jrti)?;
                let col_te = list_nth(
                    crate::pg::planner_list(&(read::query_target_list(crate::pg::planner_node(&g.cast()))).cast()),
                    list_len(crate::pg::planner_node(&vars.cast())),
                )
                .as_ptr()
                .cast::<sift_abi::PgList>()
                .cast::<c_void>();
                let col = throwing::var_from_entry(u64::from(rti), col_te.cast())?;
                set::var_nulling(col, (nulled).as_ptr());
                d.changed = true;
                let res = if lookup {
                    let (expr, columns, nulling) = unsafe {
                        (
                            PgRef::from_raw(e.cast()),
                            PgListRef::from_raw(vars.cast()),
                            PgSet::from_raw(nulled.as_ptr().cast()),
                        )
                    };
                    let lr = lookup_col_mut(expr, columns, rti, nulling)?;
                    if tag_of(crate::pg::planner_node(&crate::pg::node_ptr(lr))) == TAG_VAR {
                        lr
                    } else {
                        let (et, etm, ec) =
                            expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(e.cast()) })?;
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
    let kids = super::children(node, true, None)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(decor_mutator(k, d)?);
    }
    d.here = saved;
    expr_replace_kids(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw((n).cast()) }, &mut nkids)
}

fn wrap_lateral_mut(
    n: Option<PgRef<'_, sys::Node>>,
    lrti: u32,
    defs: PgListRef<'_, sys::Node>,
    tlist: PgListRef<'_, sys::Node>,
    pres_key: Option<PgRef<'_, sys::Node>>,
    depth: &mut i32,
) -> Result<u64, SiftError> {
    let Some(node) = n else { return Ok(0) };
    let n = node.as_ptr().cast::<PgNode>();
    let t = tag_of(crate::pg::planner_node(&n));
    if t == TAG_VAR {
        let v0 = nodes::var(crate::pg::planner_node(&n));
        let att = v0[1] as i64 as i16;
        if (v0[2] as u32 as i32) == *depth && (v0[0] as u32) == lrti && att >= 1 && i32::from(att) <= defs.len() as i32
        {
            let def = defs.get(att as usize - 1);
            let is_cnt = if def.is_some() {
                let te = list_nth(crate::pg::planner_list(&tlist.as_ptr().cast()), i32::from(att) - 1)
                    .as_ptr()
                    .cast::<c_void>();
                let te_e = (read::tle_expr(crate::pg::planner_node(&te.cast()))).cast::<c_void>();
                tag_of(crate::pg::planner_node(&te_e.cast())) == TAG_AGGREF
                    && agg_empty_kind_rs(unsafe { PgRef::from_raw(te_e.cast()) })? == 2
            } else {
                false
            };
            match choose_lateral_wrap(def.is_some(), is_cnt) {
                LateralWrapKind::Coalesce => {
                    return coalesce_const(copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(n) })?, def);
                }
                LateralWrapKind::CaseIsNull => {
                    let kv =
                        copy_object(pres_key.map_or(None, |p| unsafe {
                            sift_pg_base::pg::borrow::PgRef::from_raw(p.as_ptr().cast())
                        }))?;
                    let v1 = nodes::var_source(crate::pg::planner_node(&n));
                    set::var_level(
                        crate::pg::required_node(&crate::pg::node_ptr(kv).cast())?,
                        v0[2] & 0xFFFF_FFFF,
                        (-1i64) as u64,
                    );
                    set::var_nulling(kv, (bms_copy(v1[1])?).as_ptr());
                    return make_case_when_expr(
                        make_null_test(kv, false, -1)?,
                        copy_object(crate::pg::opt_abi(def))?,
                        copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(n) })?,
                        (v0[2] >> 32) as u32,
                        v0[3] as u32,
                    );
                }
                LateralWrapKind::None => {}
            }
        }
        return Ok(n as usize as u64);
    }
    let nested = i32::from(t == TAG_QUERY);
    *depth += nested;
    let mut nkids = super::children(node, true, Some(0))?
        .map(|kid| wrap_lateral_mut(kid, lrti, defs, tlist, pres_key, depth))
        .collect::<Result<Vec<_>, _>>()?;
    *depth -= nested;
    if t == TAG_QUERY {
        query_replace_kids(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(n) }, &mut nkids, 0)
    } else {
        expr_replace_kids(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(n) }, &mut nkids)
    }
}

impl<'pg> FlatRewriteHost for PgCteHost<'pg> {
    fn inspect_key_eq(&mut self, c: NodeOpt<'pg>) -> Result<(KeyEqInput, NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
        let u = (c.as_ptr()).cast::<c_void>();
        let mut inp = KeyEqInput::default();
        let (mut lv, mut rv) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
        if tag_of(crate::pg::planner_node(&u.cast())) == TAG_OPER_EXPR {
            let eo = nodes::operator(crate::pg::planner_operator(&u.cast()));
            if list_len(crate::pg::planner_node(&crate::pg::node_ptr(eo[3]))) == 2 {
                let l = list_first(crate::pg::planner_list(&crate::pg::node_ptr(eo[3]))).as_ptr().cast::<c_void>();
                let r = list_nth(crate::pg::planner_list(&crate::pg::node_ptr(eo[3])), 1).as_ptr().cast::<c_void>();
                let sl = crate::plan::host::pg::ast_strip_relabel(l.cast());
                let sr = crate::plan::host::pg::ast_strip_relabel(r.cast());
                inp.is_op_2args = true;
                inp.opno = eo[0] as u32;
                inp.inputcollid = (eo[2] >> 32) as u32;
                inp.l_is_var = tag_of(crate::pg::planner_node(&sl)) == TAG_VAR;
                inp.r_is_var = tag_of(crate::pg::planner_node(&sr)) == TAG_VAR;
                if inp.l_is_var && inp.r_is_var {
                    lv = sl.cast();
                    rv = sr.cast();
                    let lv0 = nodes::var(crate::pg::planner_node(&lv));
                    let rv0 = nodes::var(crate::pg::planner_node(&rv));
                    let lt = expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(l.cast()) })?.0;
                    let rt = expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(r.cast()) })?.0;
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
                        inp.cross_eq_opr = crate::plan::host::pg::family_member(
                            u64::from(opf),
                            u64::from(lt),
                            u64::from(rt),
                            (BTEQUAL_STRATEGY_NUMBER as u64) as i64,
                        )? as u32;
                    }
                }
            }
        }
        Ok((inp, unsafe { borrow_node(lv) }, unsafe { borrow_node(rv) }))
    }

    fn query_quals_implicit(&mut self, q: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let jt = read::query_jointree(crate::pg::tagged(q).and_then(|node| node.cast()));
        let ql = make_ands_implicit(read::from_quals(crate::pg::planner_node(&jt.cast())).cast())?;
        Ok(list_to_vec(unsafe {
            sift_pg_base::pg::borrow::PgListRef::from_raw((ql.cast::<sift_abi::PgList>()).cast())
        })?
        .into_iter()
        .map(pg_ptr)
        .collect())
    }

    fn sublink_kind_and_sub(&self, sl: NodeOpt<'pg>) -> (bool, bool, NodeOpt<'pg>) {
        let s = nodes::sublink(crate::pg::planner_node(&sl.as_ptr().cast()));
        (s[0] == 3, s[0] == 0, pg_ptr(s[2]))
    }

    fn unique_lookup_ok(&mut self, s: NodeOpt<'pg>, eqs: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let su = s.as_ptr().cast::<c_void>();
        let q0 = nodes::query(unsafe { PgRef::from_raw(su.cast()) });
        if ((q0[0] >> 1) & 1) != 0 || crate::plan::host::pg::ast_vars_at_level(crate::pg::node_ptr(q0[3]), 1)? != 0 {
            return Ok(false);
        }
        let relid = nodes::rte(unsafe {
            PgRef::from_raw(rt_fetch(1, crate::pg::planner_list(&crate::pg::node_ptr(q0[1]))).as_ptr().cast())
        })[1] as u32;
        let rk = catalog::relation_name(u64::from(relid))?.1 as u8;
        let has_sub = catalog::attribute_type(u64::from(relid), 0)?.1 != 0;
        if rk != RELKIND_RELATION || has_sub {
            return Ok(false);
        }
        let eq_vec = list_to_vec(unsafe {
            sift_pg_base::pg::borrow::PgListRef::from_raw((eqs.as_ptr().cast::<sift_abi::PgList>()).cast())
        })?;
        let mut keys = Vec::with_capacity(eq_vec.len());
        for eq in eq_vec {
            let inv = run_key_eq(unsafe { PgRef::from_raw(crate::pg::node_ptr(eq).cast()) })?.map(|pair| pair.0);
            let eo = nodes::operator(crate::pg::planner_operator(&crate::pg::node_ptr(eq)));
            let coll = (eo[2] >> 32) as u32;
            if !coll_det(coll)? {
                return Ok(false);
            }
            keys.push(UniqueIndexKey {
                expr: unsafe { PgRef::from_raw(inv.as_ptr().cast::<sift_abi::PgNode>().cast_const().cast()) },
                opno: eo[0] as u32,
                collid: coll,
                null_safe: false,
            });
        }
        unique_index_on(relid, 1, keys.len(), 0, &keys, PgListRef::NIL, INDEX_MAX_KEYS as i32)
    }

    fn tlist_empty_agg_kind(&mut self, s: NodeOpt<'pg>) -> Result<(bool, bool), SiftError> {
        let tl = list_to_vec(unsafe {
            sift_pg_base::pg::borrow::PgListRef::from_raw(
                (read::query_target_list(crate::pg::tagged(s).and_then(|node| node.cast()))).cast(),
            )
        })?;
        let mut all_null = true;
        let mut count_zero = false;
        for &te in &tl {
            let e = read::tle_expr(crate::pg::planner_node(&crate::pg::node_ptr(te)));
            let kind = if tag_of(crate::pg::planner_node(&e.cast())) == TAG_AGGREF {
                agg_empty_kind_rs(unsafe { PgRef::from_raw(e.cast()) })?
            } else {
                0
            };
            all_null &= kind == 1;
            count_zero = tl.len() == 1 && kind == 2 && (nodes::target_entry(te)[2] >> 32) == 0;
        }
        Ok((all_null, count_zero))
    }

    fn copy_ungrouped_subquery(&mut self, sub: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        let s = crate::pg::node_ptr(copy_object(unsafe {
            sift_pg_base::pg::borrow::PgRef::from_raw((sub.as_ptr()).cast())
        })?);
        let q0 = nodes::query(unsafe { PgRef::from_raw(s.cast()) });
        if ((q0[0] >> 23) & 1) != 0 && list_len(crate::pg::planner_node(&crate::pg::node_ptr(q0[1]))) == 2 {
            let last_rte = list_nth(crate::pg::planner_list(&crate::pg::node_ptr(q0[1])), 1).as_ptr().cast::<c_void>();
            if (nodes::rte(unsafe { PgRef::from_raw(last_rte.cast()) })[0] & 0xFF) == 7 {
                let query = crate::pg::required_node::<sift_pg_sys::pg::Query>(&s)?;
                let ntl =
                    ungroup_expr_impl(crate::pg::opt_abi(Some(query)), crate::pg::opt_abi(query.target_list().node()))?;
                set::target_list(query, ntl.as_ptr());
                set::rtable(crate::pg::required_node(&s)?, crate::plan::host::pg::delete_last(q0[1] as *mut _)?);
                set::has_group_rte(crate::pg::required_node(&s)?, 0);
            }
        }
        Ok(unsafe { borrow_node(s) })
    }

    fn lateral_empty_defaults_ok(
        &mut self,
        q: NodeOpt<'pg>,
        lrti: u32,
        jrti: u32,
        s: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        let (query, sub) = unsafe { (PgRef::from_raw(q.as_ptr().cast()), PgRef::from_raw(s.as_ptr().cast())) };
        let (_, mut ok, any_nn) = lateral_empty_defaults(sub)?;
        if ok
            && any_nn
            && let Some(query) = query
        {
            let mut depth = 0i32;
            let mut found = false;
            for k in super::children(query, false, Some(0))? {
                if whole_row_walk(k, lrti, jrti, &mut depth)? {
                    found = true;
                    break;
                }
            }
            ok = !found;
        }
        Ok(ok)
    }

    fn lateral_keys_in_scope(&mut self, left: NodeOpt<'pg>, eqs: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let outer = crate::plan::host::pg::ast_varnos_at_level(eqs.as_ptr().cast(), core::ptr::null_mut(), 1)?;
        let scope = crate::plan::host::pg::ast_jointree_relids(left.as_ptr().cast(), 0, 0)?;
        let (outer_set, scope_set) = unsafe {
            (
                sift_pg_base::pg::borrow::PgSet::from_raw(outer.cast()),
                sift_pg_base::pg::borrow::PgSet::from_raw(scope.cast()),
            )
        };
        bms_is_subset(outer_set, scope_set)
    }

    fn is_on_true_const(&self, quals: NodeOpt<'pg>) -> bool {
        let u = (quals.as_ptr()).cast::<c_void>();
        if u.is_null() {
            return true;
        }
        if tag_of(crate::pg::planner_node(&u.cast())) != TAG_CONST {
            return false;
        }
        let k = nodes::constant(crate::pg::planner_node(&u.cast()));
        ((k[2] >> 32) & 1) == 0 && k[3] != 0
    }

    fn emit_decorrelate_lateral(
        &mut self,
        q: NodeOpt<'pg>,
        lrti: u32,
        join_expr: NodeOpt<'pg>,
        g: NodeOpt<'pg>,
        eqs: NodeOpt<'pg>,
        rest: NodeOpt<'pg>,
    ) -> Result<(), SiftError> {
        let (qu, gu) = (q.as_ptr().cast::<c_void>(), g.as_ptr().cast::<c_void>());
        let mut j = (join_expr.as_ptr()).cast::<c_void>();
        let query = unsafe { PgRef::from_raw(gu.cast()) };
        let g0 = nodes::query(query);
        let g1 = nodes::grouping(query);
        let g2 = nodes::ordering(query);
        let (defs, ok, any_nn) = if g1[0] == 0 && g2[2] == 0 && ((g0[0] >> 1) & 1) != 0 {
            lateral_empty_defaults(query)?
        } else {
            (None, false, false)
        };
        if j.is_null() {
            let fl = read::from_list(crate::pg::planner_node(
                &read::query_jointree(crate::pg::planner_node(&qu.cast())).cast(),
            ))
            .cast::<c_void>();
            let larg = if list_len(crate::pg::planner_node(&fl.cast())) == 2 {
                list_first(crate::pg::planner_list(&fl.cast())).as_ptr().cast::<c_void>()
            } else {
                make_from_expr(
                    unsafe {
                        sift_pg_base::pg::borrow::PgRef::from_raw(crate::plan::host::pg::delete_last(list_copy(
                            fl.cast(),
                        )?)?)
                    },
                    0,
                )?
                .as_ptr()
                .cast()
            };
            j = unsafe {
                make_join_expr(PgRef::from_raw(qu.cast()), 0, PgRef::from_raw(larg.cast()), make_rtr(lrti)?)
            }?
            .as_ptr()
            .cast();
            set::from_list(crate::pg::required_node(&qu.cast())?, list_make1(j.cast())?);
        }
        let j0 = nodes::join(crate::pg::planner_node(&j.cast()));
        if g1[0] == 0 && g2[2] == 0 && (j0[0] & 0xFFFF_FFFF) != 1 {
            let jrti = (j0[0] >> 32) as u32;
            let nulled = bms_make_singleton(jrti as i32)?;
            set::join_identity(crate::pg::required_node(&j.cast())?, 1, u64::from(jrti));
            let jrte = rt_fetch(
                jrti,
                crate::pg::planner_list(&read::query_rtable(crate::pg::planner_node(&qu.cast())).cast()),
            )
            .as_ptr()
            .cast::<c_void>();
            set::join_type(unsafe { live(jrte)? }, 1);
            add_nulling_relids_impl(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(qu.cast()) }, lrti, nulled)?;
            let jt = read::query_jointree(crate::pg::planner_node(&qu.cast())).cast::<PgNode>();
            j = (find_join_for_rti(self, unsafe { borrow_node(jt) }, lrti).as_ptr()).cast();
        }
        let orig_tl = read::query_target_list(crate::pg::planner_node(&gu.cast())).cast::<c_void>();
        let orig_len = list_len(crate::pg::planner_node(&orig_tl.cast()));
        let saved_tl = if ok && any_nn { list_copy(orig_tl.cast())? } else { ptr::null_mut() };
        let lrte =
            rt_fetch(lrti, crate::pg::planner_list(&read::query_rtable(crate::pg::planner_node(&qu.cast())).cast()))
                .as_ptr()
                .cast::<c_void>();
        let (query_ref, rte_ref, eq_list, rest_list) = unsafe {
            (
                PgRef::from_raw(gu.cast()),
                live(lrte)?,
                PgListRef::from_raw(eqs.as_ptr().cast()),
                PgListRef::from_raw(rest.as_ptr().cast()),
            )
        };
        let on = group_by_ties(query_ref, rte_ref, lrti, eq_list, rest_list, true)?;
        set::join_quals(crate::pg::required_node(&j.cast())?, make_ands_explicit(on)?);
        if ok && any_nn {
            let te = list_nth(
                crate::pg::planner_list(&(read::query_target_list(crate::pg::planner_node(&gu.cast()))).cast()),
                orig_len,
            )
            .as_ptr()
            .cast::<sift_abi::PgList>()
            .cast::<c_void>();
            let pres_key = crate::pg::node_ptr(throwing::var_from_entry(u64::from(lrti), te.cast())?);
            let mut depth = 0i32;
            let flags = QTW_DONT_COPY_QUERY | QTW_IGNORE_CTE_SUBQUERIES;
            let kids = query_kids(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(qu.cast()) }, true, flags)?;
            let mut nkids = Vec::with_capacity(kids.len());
            let (defaults, targets, key) = unsafe {
                (
                    PgListRef::from_raw(defs.as_ptr().cast()),
                    PgListRef::from_raw(saved_tl.cast()),
                    PgRef::from_raw(pres_key.cast()),
                )
            };
            for k in kids {
                let child = unsafe { PgRef::from_raw(k.cast()) };
                nkids.push(wrap_lateral_mut(child, lrti, defaults, targets, key, &mut depth)?);
            }
            let _ =
                query_replace_kids(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(qu.cast()) }, &mut nkids, flags)?;
        }
        Ok(())
    }

    fn run_decorrelate_level_pass(&mut self, q: NodeOpt<'pg>, is_flat: bool) -> Result<bool, SiftError> {
        let qu = q.as_ptr().cast::<c_void>();
        let Some(query) = (unsafe { PgRef::from_raw(qu.cast()) }) else { return Ok(false) };
        let mut d = DecorState { q: query, changed: false, here: true, in_where: false, done: Vec::new() };
        if let Some((_, entry, expr)) = group_entry(Some(query)) {
            set::group_exprs(entry, decor_mutator(expr, &mut d)?);
        }
        let gclause = read::query_group_clause(crate::pg::planner_node(&qu.cast())).cast::<c_void>();
        for te in list_to_vec(unsafe {
            sift_pg_base::pg::borrow::PgListRef::from_raw(
                (read::query_target_list(crate::pg::planner_node(&qu.cast()))).cast(),
            )
        })? {
            let sref = nodes::target_entry(te)[2] as u32;
            if !throwing::group_clause(u64::from(sref), gclause.cast())?.is_null() {
                d.here = true;
                let ne = decor_mutator(
                    unsafe {
                        PgRef::from_raw((read::tle_expr(crate::pg::planner_node(&crate::pg::node_ptr(te)))).cast())
                    },
                    &mut d,
                )?;
                set::target_expr(crate::pg::required_node(&crate::pg::node_ptr(te))?, ne);
            }
        }
        d.in_where = true;
        d.here = true;
        let jt = read::query_jointree(crate::pg::planner_node(&qu.cast()));
        let (quals, having, targets) = unsafe {
            (
                PgRef::from_raw(read::from_quals(crate::pg::planner_node(&jt.cast())).cast()),
                PgRef::from_raw(read::query_having_qual(crate::pg::planner_node(&qu.cast())).cast()),
                PgRef::from_raw(read::query_target_list(crate::pg::planner_node(&qu.cast())).cast()),
            )
        };
        set::query_quals(crate::pg::required_node(&qu.cast())?, decor_mutator(quals, &mut d)?);
        d.in_where = false;
        d.here = false;
        set::having(qu as usize as u64, decor_mutator(having, &mut d)?);
        d.here = is_flat;
        let ntl = crate::pg::node_ptr(decor_mutator(targets, &mut d)?);
        set::target_list(crate::pg::required_node(&qu.cast())?, ntl);
        Ok(d.changed)
    }
    fn count_nonjunk_tlist(&self, tlist: NodeOpt<'pg>) -> usize {
        crate::plan::host::pg::nonjunk_count(tlist.as_ptr().cast()).map_or(0, |n| n as usize)
    }
    fn node_may_raise(&mut self, n: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(safety::node_may_raise_impl(crate::pg::planner_node(&n.as_ptr().cast()))?)
    }
    fn contain_vars_lvl1(&mut self, n: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(crate::plan::host::pg::ast_vars_at_level((n.as_ptr()).cast(), 1)? != 0)
    }
    fn topk_limit(&mut self, s: NodeOpt<'pg>) -> Result<i32, SiftError> {
        Ok(topk_limit_impl(s)?.0)
    }
    fn rel_scannable(&mut self, relid: u32) -> Result<bool, SiftError> {
        Ok(keys_src::rel_scannable_impl(relid)?)
    }
}

// ---- Rust-callable helpers + C-ABI entrypoints ----

pub(crate) fn run_key_eq(
    c: Option<PgRef<'_, sys::Node>>,
) -> Result<Option<(PgRef<'_, sys::Node>, PgRef<'_, sys::Node>)>, SiftError> {
    let Some(c) = c else { return Ok(None) };
    let Some((inner, outer)) = run_key_equality(&mut PgCteHost::default(), crate::pg::opt_abi(Some(c)))? else {
        return Ok(None);
    };
    // Both operands belong to the expression tree.
    Ok(unsafe { PgRef::from_raw(inner.as_ptr().cast()).zip(PgRef::from_raw(outer.as_ptr().cast())) })
}

pub(crate) fn run_one_table_fn(s: Option<PgRef<'_, sys::Query>>) -> Result<bool, SiftError> {
    let Some(s) = s else { return Ok(false) };
    run_one_table(&mut PgCteHost::default(), crate::pg::opt_abi(Some(s)))
}

pub(crate) fn run_split_ties_fn(
    s: PgRef<'_, sys::Query>,
) -> Result<Option<(PgListRef<'_, sys::Node>, PgListRef<'_, sys::Node>)>, SiftError> {
    Ok(run_split_ties(&mut PgCteHost::default(), crate::pg::opt_abi(Some(s)))?.map(|(eqs, rest)| unsafe {
        (PgListRef::from_raw(eqs.as_ptr().cast()), PgListRef::from_raw(rest.as_ptr().cast()))
    }))
}

pub unsafe extern "C" fn sift_agg_one_table(s: *const c_void) -> bool {
    unsafe { run_pg(false, || run_one_table_fn(PgRef::from_raw(s.cast()))) }
}

pub fn sift_agg_flat_decorrelate(q: Option<PgRef<'_, sys::Query>>) -> Result<bool, SiftError> {
    let Some(q) = q else { return Ok(false) };
    run_flat_decorrelate(&mut PgCteHost::default(), crate::pg::opt_abi(Some(q)), |h, rte| h.rte_info(rte).relid)
}
