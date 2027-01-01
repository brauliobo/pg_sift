#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::abi::rewrite::{
    AGG_CMP_NE, REWRITE_TAG_AGGREF as TAG_AGGREF, REWRITE_TAG_ARRAY_EXPR as TAG_ARRAY_EXPR,
    REWRITE_TAG_BOOL_TEST as TAG_BOOL_TEST, REWRITE_TAG_CASE_EXPR as TAG_CASE_EXPR,
    REWRITE_TAG_COALESCE as TAG_COALESCE, REWRITE_TAG_DISTINCT_EXPR as TAG_DISTINCT_EXPR,
    REWRITE_TAG_JSON_EXPR as TAG_JSON_EXPR, REWRITE_TAG_LIST as TAG_LIST, REWRITE_TAG_PARAM as TAG_PARAM,
    REWRITE_TAG_PHV as TAG_PHV, REWRITE_TAG_RELABEL as TAG_RELABEL, REWRITE_TAG_ROW_CMP as TAG_ROW_CMP,
    REWRITE_TAG_SUBLINK as TAG_SUBLINK, REWRITE_TAG_SUBPLAN as TAG_SUBPLAN, REWRITE_TAG_VAR as TAG_VAR,
    REWRITE_TAG_WINDOW_FUNC as TAG_WINDOW_FUNC, TAG_BOOL_EXPR, TAG_CASE_WHEN, TAG_COERCE_IO, TAG_FUNC_EXPR,
    TAG_MINMAX_EXPR, TAG_NULL_TEST, TAG_OPER_EXPR,
};
use crate::plan::bridge::ast_helpers::{collect_union_arms_impl, query_is_simple_arm_impl, single_rel_query_impl};
use crate::plan::bridge::pg::{
    bms_add_member, bms_free, copy_node, expr_type_mod_coll, lappend, list_first, list_free, list_len, list_make1,
    list_make1_int, list_make1_oid, list_member, list_nth_int, list_nth_oid, list_ptrs, make_alias, make_andclause,
    make_int4_const, make_orclause, make_string_node, make_tlist_entry, rt_fetch, run_pg, tag_of, vec_to_list,
};

use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::consts::F_UNNEST_ANYARRAY;
use crate::plan::cte::exports::sift_agg_lateral_raising_ok;
use crate::plan::host::client::read;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::host::{fields, rewrite as nodes, snapshot};
use crate::plan::join::pg::u64_p;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{FIRST_NORMAL_OID, INT4OID};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::borrow::{PgListRef, PgOidList, PgRef};
use sift_pg_base::pg::planner::live;
use sift_pg_sys::pg as sys;
use sift_pg_sys::pg::RTEKind;

use sift_planner::plan_rewrites::dispatch_entry;
fn mask_uncond_mut<'pg>(n: NodeOpt<'pg>, uncond: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    if n.is_none() {
        return Ok(None);
    }
    if list_member(uncond, n)? {
        return crate::plan::cte::tree::make_var(1, 1, expr_type_mod_coll(n)?.0, -1, 0, 0);
    }
    super::replace_expr_kids(n, &mut |k| mask_uncond_mut(k, uncond))
}
fn lu_tag_info(a: NodeOpt<'_>) -> Result<[u64; 4], SiftError> {
    if a.is_none() {
        return Ok([0; 4]);
    }
    Ok(match tag_of(crate::pg::planner_node(&a.as_ptr())) {
        TAG_OPER_EXPR => {
            [3, read::op_no(a.as_ptr()), crate::plan::host::client::fd_get(a.as_ptr(), fields::FD_OPEXPR_ARGS), 0]
        }
        TAG_DISTINCT_EXPR => {
            let [op, _, args, _] = nodes::comparison(crate::pg::tagged(a).and_then(|node| node.cast()));
            [4, op, args, 0]
        }
        TAG_FUNC_EXPR => [
            5,
            read::func_id(crate::pg::tagged(a).and_then(|node| node.cast())),
            crate::plan::host::client::fd_get(a.as_ptr(), fields::FD_FUNCEXPR_ARGS),
            0,
        ],
        TAG_BOOL_EXPR => [
            6,
            read::bool_op(crate::pg::tagged(a).and_then(|node| node.cast())).min(2),
            crate::plan::host::client::fd_get(a.as_ptr(), fields::FD_BOOLEXPR_ARGS),
            0,
        ],
        tag @ (TAG_COERCE_IO | TAG_RELABEL) => {
            let coerce = tag == TAG_COERCE_IO;
            let [arg, ty, _, _] = if coerce {
                nodes::coerce_io(crate::pg::tagged(a).and_then(|node| node.cast()))
            } else {
                nodes::relabel(crate::pg::tagged(a).and_then(|node| node.cast()))
            };
            [if coerce { 7 } else { 8 }, ty, arg, 0]
        }
        TAG_NULL_TEST => [
            9,
            u64::from(read::null_test(crate::pg::tagged(a).and_then(|node| node.cast())) != 0),
            crate::plan::host::client::fd_get(a.as_ptr(), fields::FD_NULLTEST_ARG),
            0,
        ],
        TAG_VAR => [12, read::var_type(a.as_ptr()), 0, 0],
        TAG_CASE_EXPR => [1, u64::from(expr_type_mod_coll(a)?.0), 0, 0],
        TAG_CASE_WHEN => {
            let w = nodes::case_when(crate::pg::tagged(a).and_then(|node| node.cast()));
            [2, 0, w[0], w[1]]
        }
        TAG_LIST => [10, 0, 0, 0],
        TAG_BOOL_TEST => [11, 0, crate::plan::host::client::fd_get(a.as_ptr(), fields::FD_BOOLEANTEST_ARG), 0],
        _ => [0; 4],
    })
}
fn lu_rebuild_node<'pg>(c: i32, a: NodeOpt<'pg>, b: u64, in_u64: &[u64]) -> Result<NodeOpt<'pg>, SiftError> {
    let make = |kind| crate::plan::host::pg::make_or_copy(kind, a.as_ptr());
    let copy = match c {
        2 => {
            let cx = make(11)?;
            set::case_results(crate::pg::required_node(&cx)?, in_u64[0], in_u64[1]);
            let mut args = ptr::null_mut::<PgNode>();
            for (idx, w) in
                list_ptrs(crate::pg::u64_const::<PgNode>(nodes::case_expr(crate::pg::planner_node(&cx))[1])).enumerate()
            {
                let nw = crate::plan::host::pg::make_or_copy(12, w)?;
                set::when_results(crate::pg::required_node(&nw)?, in_u64[2 + idx * 2], in_u64[3 + idx * 2]);
                args = (lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw((args.cast::<sift_abi::PgList>()).cast()) },
                    nw as usize as u64,
                )?)
                .as_ptr()
                .cast();
            }
            set::case_args(crate::pg::required_node(&cx)?, args.cast());
            cx
        }
        3 => {
            let copy = make(13)?;
            set::coalesce_args(crate::pg::required_node(&copy)?, crate::pg::node_ptr(b));
            copy
        }
        5 => {
            let copy = make(14)?;
            set::boolean_args(crate::pg::required_node(&copy)?, b);
            copy
        }
        6 => {
            let copy = make(15)?;
            set::row_args(crate::pg::required_node(&copy)?, in_u64[0], in_u64[1]);
            copy
        }
        7 => {
            let je = make(16)?;
            set::json_input(crate::pg::required_node(&je)?, in_u64[0], in_u64[1]);
            let jb = nodes::json_defaults(crate::pg::tagged(a).and_then(|node| node.cast()));
            let oe = if jb[0] != 0 {
                let n = crate::plan::host::pg::make_or_copy(17, ptr::null_mut())?;
                set::behavior_expr(unsafe { sift_pg_base::pg::planner::live(n)? }, in_u64[3]);
                n
            } else {
                ptr::null_mut()
            };
            set::json_defaults(crate::pg::required_node(&je)?, in_u64[2], oe);
            if jb[2] != 0 {
                let n = crate::plan::host::pg::make_or_copy(17, ptr::null_mut())?;
                set::behavior_expr(unsafe { sift_pg_base::pg::planner::live(n)? }, in_u64[4]);
                set::json_error(crate::pg::required_node(&je)?, n);
            }
            je
        }
        _ => return Ok(None),
    };
    Ok(unsafe { borrow_node(copy) })
}
fn lu_ext_dispatch(
    short_fn: Option<crate::plan::host::pg::Mutator>,
    short_ctx: NodeOpt<'_>,
    in_short: Option<&core::cell::Cell<c_int>>,
    op: u32,
    a_opt: NodeOpt<'_>,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    let a = a_opt.map_or(ptr::null_mut(), PgRef::as_ptr);
    let mut out = [0u64; 4];
    match op {
        200 => {
            let limits = snapshot::expression_limits();
            out[0] = limits.union_arms;
            out[1] = limits.union_distinct;
        }
        201 => {
            let bp = crate::pg::node_ptr(b);
            let (s0, s1) =
                (nodes::set_operation(crate::pg::planner_node(&bp)), nodes::set_columns(crate::pg::planner_node(&bp)));
            let want_all = ((s0[0] >> 8) & 1) != 0;
            let mut refs = sift_pg_base::pg::borrow::PgListRef::NIL;
            let mut ok = collect_union_arms_impl(
                unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(a) },
                unsafe {
                    sift_pg_base::pg::borrow::PgRef::from_raw(
                        read::query_set_operations(crate::pg::planner_node(&a)).cast(),
                    )
                },
                want_all,
                c,
                &mut refs,
            )?;
            if ok {
                let rt = read::query_rtable(crate::pg::planner_node(&a)).cast::<c_void>();
                for rf in list_ptrs(refs.as_ptr().cast()) {
                    let sub = crate::pg::node_ptr(
                        nodes::rte_source(rt_fetch(
                            read::range_index(crate::pg::planner_node(&rf)) as u32,
                            crate::pg::planner_list(&rt.cast()),
                        ))[0],
                    );
                    let jt = nodes::from(crate::pg::planner_node(
                        &read::query_jointree(crate::pg::planner_node(&sub)).cast(),
                    ));
                    if !query_is_simple_arm_impl(
                        unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(sub) },
                        false,
                        false,
                    ) || jt[0] != 0
                        || jt[1] != 0
                        || throwing::volatile(read::query_target_list(crate::pg::planner_node(&sub)).cast())? != 0
                    {
                        ok = false;
                        break;
                    }
                }
            }
            out = [
                u64::from(ok),
                crate::pg::p2u(refs.as_ptr()),
                u64::from(want_all) | ((list_len(crate::pg::planner_node(&crate::pg::node_ptr(s0[3]))) as u64) << 32),
                list_len(crate::pg::planner_node(&crate::pg::node_ptr(s1[2]))) as u64,
            ];
        }
        203 => {
            let bp = crate::pg::node_ptr(b);
            let (s0, s1) =
                (nodes::set_operation(crate::pg::planner_node(&bp)), nodes::set_columns(crate::pg::planner_node(&bp)));
            let nty = list_len(crate::pg::planner_node(&crate::pg::node_ptr(s0[3])));
            let mut ti = 0i32;
            let mut cols = ptr::null_mut::<PgNode>();
            let mut failed = false;
            for te in list_ptrs(read::query_target_list(crate::pg::planner_node(&a)).cast()) {
                let t = nodes::target_entry(u64_p(te));
                if (t[2] >> 32) != 0 {
                    continue;
                }
                if ti >= nty {
                    failed = true;
                    break;
                }
                let e = copy_node(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(t[0])) })?;
                let e_u = u64_p((e).as_ptr());
                let _ =
                    crate::plan::host::pg::ast_increment_levels(crate::pg::node_ptr(e_u), ((-1i64) as u64) as i64, 1)?;
                let et = expr_type_mod_coll(e)?.0;
                let tty = list_nth_oid(s0[3], ti)?;
                let ttm = list_nth_int(crate::pg::planner_ints(&crate::pg::node_ptr(s1[0])), ti);
                let ce = throwing::coerce(e_u, u64::from(et), u64::from(tty), ttm as i64 as u64, 0)?;
                if ce == 0 {
                    failed = true;
                    break;
                }
                cols = lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw((cols.cast::<sift_abi::PgList>()).cast()) },
                    ce,
                )?
                .as_ptr()
                .cast();
                ti += 1;
            }
            out[0] = if !failed && ti == nty { (cols) as usize as u64 } else { 0 };
        }
        204 => match c {
            0 => {
                let s1 = nodes::set_columns(crate::pg::planner_node(&a));
                out[0] = s1[1];
                out[1] = s1[2];
            }
            4 => {
                out[0] = nodes::set_operation(crate::pg::planner_node(&a))[3];
                out[1] = nodes::set_columns(crate::pg::planner_node(&a))[1];
            }
            1 => out[0] = nodes::sort_group(a as usize as u64)[1],
            _ => {
                let l = vec_to_list(in_u64)?;
                let l_ref = unsafe { PgListRef::from_raw(l.as_ptr().cast()) };
                out[0] = if c == 2 {
                    crate::pg::p2u(crate::pg::node_raw(make_orclause(l_ref)?)) as u64
                } else {
                    make_andclause(l_ref)?
                };
            }
        },
        205 => {
            let vals = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
            let vals_entry = unsafe { live(vals)? };
            set::rte_kind(vals_entry, RTEKind::RTE_VALUES);
            let mut vlists = ptr::null_mut::<PgNode>();
            for k in 1..=in_u64[1] as i32 {
                vlists = (lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(vlists.cast()) },
                    (list_make1(crate::pg::node_ptr(make_int4_const(k)?))?) as usize as u64,
                )?)
                .as_ptr()
                .cast();
            }
            unsafe {
                set::column_types(
                    vals_entry,
                    PgOidList::from_raw(crate::pg::node_ptr(list_make1_oid(INT4OID)?).cast()),
                    list_make1_int(-1)?,
                );
                set::column_values(
                    vals_entry,
                    PgOidList::from_raw(crate::pg::node_ptr(list_make1_oid(0)?).cast()),
                    PgListRef::from_raw(vlists.cast()),
                );
            }
            set::eref(
                crate::pg::required_node(&vals)?,
                make_alias(b"arms", unsafe {
                    sift_pg_base::pg::borrow::PgRef::from_raw(list_make1(crate::pg::node_ptr(make_string_node(b"i")?))?)
                })?,
            );
            set::from_entry(vals_entry);
            let mut names = Vec::new();
            if c == 1 {
                let cn = nodes::column_names(unsafe { PgRef::from_raw(crate::pg::node_ptr(b).cast()) }).as_ptr().cast();
                names.push(
                    nodes::string_value(crate::pg::planner_node(
                        &list_first(crate::pg::planner_list(&cn)).as_ptr().cast(),
                    ))[0],
                );
            } else {
                for te in list_ptrs(read::query_target_list(crate::pg::planner_node(&a)).cast()) {
                    let t = nodes::target_entry(u64_p(te));
                    if (t[2] >> 32) == 0 {
                        names.push(crate::pg::node_ptr(t[3]));
                    }
                }
            }
            let mut tl = ptr::null_mut::<PgNode>();
            for (col, &nm) in names.iter().enumerate() {
                tl = (lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(tl.cast()) },
                    make_tlist_entry(
                        in_u64[2 + col],
                        (col + 1) as i16,
                        unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(nm) },
                        false,
                    )?,
                )?)
                .as_ptr()
                .cast();
            }
            let nq = single_rel_query_impl(
                unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(vals) },
                None,
                in_u64[0],
                unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(tl.cast()) },
            )?;
            if c == 0 {
                set::source(nq, nodes::statement(unsafe { PgRef::from_raw(a.cast()) })[0]);
            }
            out[0] = crate::pg::p2u(nq.as_ptr());
        }
        206 => {
            let entry = unsafe { PgRef::from_raw(a.cast()) };
            let r0 = nodes::rte(entry)[0];
            let funcs = crate::pg::node_ptr(nodes::rte_join(entry)[1]);
            let cn = nodes::column_names(entry);
            let fe = if list_len(crate::pg::planner_node(&funcs)) == 1 {
                nodes::range_function(crate::pg::planner_node(
                    &list_first(crate::pg::planner_list(&funcs)).as_ptr().cast(),
                ))[0]
            } else {
                ptr::null_mut()
            };
            let ar = if !fe.is_null()
                && tag_of(crate::pg::planner_node(&fe)) == TAG_FUNC_EXPR
                && read::func_id(crate::pg::planner_node(&fe)) as u32 == F_UNNEST_ANYARRAY
            {
                let a0 = list_first(crate::pg::planner_list(&(read::func_args(crate::pg::planner_node(&fe))).cast()))
                    .as_ptr()
                    .cast::<c_void>();
                if tag_of(crate::pg::planner_node(&a0.cast())) == TAG_ARRAY_EXPR { a0 } else { ptr::null_mut() }
            } else {
                ptr::null_mut()
            };
            if ((r0 >> 23) & 1) == 0 && cn.len() == 1 && !ar.is_null() {
                let a3 = nodes::arguments(crate::pg::planner_node(&ar.cast()));
                if a3[2] == 0
                    && a3[0] != 0
                    && list_len(crate::pg::planner_node(&crate::pg::node_ptr(a3[0]))) <= c
                    && crate::plan::host::pg::ast_vars_at_level(ar.cast(), 0)? != 0
                    && throwing::volatile(ar.cast())? == 0
                    && throwing::returns_set(ar.cast())? == 0
                    && throwing::sublink(ar.cast())? == 0
                {
                    out = [
                        1,
                        a3[0],
                        a3[1],
                        u64::from(expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(fe) })?.2),
                    ];
                }
            }
        }
        207 => {
            let mut r = ptr::null_mut::<PgNode>();
            for &m in in_i32 {
                r = bms_add_member(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(r.cast()) }, m)?.as_ptr().cast();
            }
            // SAFETY: `r` is a freshly built live `Bitmapset`.
            out[0] =
                u64::from(sift_agg_lateral_raising_ok(a_opt, (c as u32 as u64) as u32, unsafe { PgRef::from_raw(r) })?);
            bms_free(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(r.cast()) })?;
        }
        208 => {
            let a_entry = unsafe { live(a)? };
            set::rte_kind(a_entry, RTEKind::RTE_SUBQUERY);
            set::subquery(crate::pg::required_node(&a)?, crate::pg::node_ptr(b));
            set::clear_functions(a_entry);
        }
        212 => {
            if c == 1 {
                out[0] = nodes::restriction(
                    list_first(crate::pg::planner_list(&a)).as_ptr().cast::<sift_abi::PgList>() as usize as u64,
                )[0];
            } else {
                let root = crate::plan::pb::typed::<sift_pg_sys::pg::PlannerInfo>(a_opt);
                if let Some(root) = root
                    && let Ok(rti) = u32::try_from(b)
                    && let Some(rel) = root.rel(rti)
                {
                    let ji = rel.joininfo();
                    if rel.baserestrictinfo().is_empty() && ji.len() <= 1 {
                        let entry = root.rte(rti);
                        let is_arms = entry.is_some_and(|r| {
                            r.alias().is_none() && r.eref().and_then(|a| a.aliasname()) == Some(c"arms")
                        });
                        out = [1, u64_p(entry.as_ptr()), u64_p(ji.as_ptr()), u64::from(is_arms)];
                    }
                }
            }
        }
        213 => {
            // SAFETY: the planner owns the list of equivalence classes.
            let classes = unsafe {
                PgListRef::<sift_pg_sys::pg::EquivalenceClass>::from_raw(
                    read::planner_classes(crate::pg::planner_node(&a)).cast(),
                )
            };
            for class in classes.iter().flatten() {
                if class.ec_relids().contains(b as u32) {
                    let ec = class.as_ptr().cast::<PgNode>();
                    for em in list_ptrs(crate::pg::u64_const::<PgNode>(nodes::equivalence_class(u64_p(ec))[3])) {
                        let e = crate::pg::node_ptr(nodes::member(crate::pg::planner_node(&em))[0]);
                        if tag_of(crate::pg::planner_node(&e)) == TAG_VAR && read::var_no(e) == b {
                            out[0] = 1;
                        }
                    }
                }
            }
        }
        214 => out = lu_tag_info(a_opt)?,
        215 => {
            let e = nodes::operator(crate::pg::planner_operator(&a));
            let opno = e[0] as u32;
            let e_args = crate::pg::node_ptr(e[3]);
            if list_len(crate::pg::planner_node(&e_args)) == 2 && opno < FIRST_NORMAL_OID {
                let neg = catalog::operator_info(u64::from(opno))?[3] as u32;
                if neg != 0 {
                    let lt = expr_type_mod_coll(unsafe {
                        sift_pg_base::pg::borrow::PgRef::from_raw(
                            list_first(crate::pg::planner_list(&e_args)).as_ptr().cast(),
                        )
                    })?
                    .0;
                    let hj = catalog::operator_strategy(u64::from(neg), 0, u64::from(lt))?.3 != 0;
                    let ne = crate::ile::safety::op_strategy_impl(opno, lt)? == AGG_CMP_NE;
                    out[0] = u64::from(hj || ne);
                }
            }
        }
        216 => {
            if c == 2 {
                out = nodes::json_defaults(crate::pg::planner_node(&a));
            } else {
                match tag_of(crate::pg::planner_node(&a)) {
                    TAG_SUBPLAN | TAG_SUBLINK | TAG_AGGREF | TAG_WINDOW_FUNC | TAG_PHV => out[0] = 1,
                    TAG_CASE_EXPR => {
                        let ce = nodes::case_expr(crate::pg::planner_node(&a));
                        out = [2, ce[0], ce[1], ce[2]];
                    }
                    TAG_COALESCE => out = [3, nodes::arguments(crate::pg::planner_node(&a))[0], 0, 0],
                    TAG_MINMAX_EXPR => out[0] = 4,
                    TAG_BOOL_EXPR => {
                        let be = nodes::boolean(crate::pg::planner_node(&a));
                        if be[0] == 0 || be[0] == 1 {
                            out = [5, be[1], 0, 0];
                        }
                    }
                    TAG_ROW_CMP => {
                        let rc = nodes::row_compare(crate::pg::planner_node(&a));
                        out = [6, rc[2], rc[3], 0];
                    }
                    TAG_JSON_EXPR => {
                        let j = nodes::json_expr(crate::pg::planner_node(&a));
                        out = [7, (j[0]) as usize as u64, (j[1]) as usize as u64, (j[2]) as usize as u64];
                    }
                    TAG_PARAM => out[0] = 8,
                    _ => {}
                }
            }
        }
        217 => {
            let uc = vec_to_list(in_u64)?;
            let masked = mask_uncond_mut(crate::plan::host::cte::expressions::copy_node(a_opt)?, unsafe {
                borrow_node((uc).as_ptr())
            })?
            .as_ptr();
            out[0] = u64::from(crate::ile::safety::node_may_raise_impl(crate::pg::planner_node(&masked))?);
            list_free(uc)?;
        }
        218 => {
            if c != 0
                && let Some(cell) = in_short
            {
                cell.set(cell.get() + 1);
            }
            let callback = short_fn.ok_or_else(|| SiftError::invariant("short mutation requires a mutator"))?;
            let r = if b != 0 {
                crate::plan::host::pg::raw_mutate_expr(a, callback, short_ctx.as_ptr())
            } else {
                unsafe { sift_pg_base::pg::pg_try_call(|| callback(a, short_ctx.as_ptr())) }
            };
            if c != 0
                && let Some(cell) = in_short
            {
                cell.set(cell.get() - 1);
            }
            out[0] = u64_p(r?);
        }
        219 => out[0] = u64_p(lu_rebuild_node(c, a_opt, b, in_u64)?.as_ptr()),
        _ => {}
    }
    Ok(out)
}
fn enter_lateral<const N: usize>(entry: u32, handles: [u64; N]) -> Result<bool, SiftError> {
    let host = PlanRestHost::new(&|op, a, b, c, u, i, _| {
        // SAFETY: `a` is 0 or a live PG node from the dispatch entry.
        let a_r = unsafe { PgRef::from_raw(crate::pg::node_ptr(a)) };
        lu_ext_dispatch(None, None, None, op, a_r, b, c, u, i)
    });
    let mut out = [0u64; 1];
    dispatch_entry(entry, &host, &handles, &mut out)?;
    Ok(out[0] != 0)
}
pub fn sift_agg_lateral_union(q: Option<PgRef<'_, sys::Query>>) -> Result<bool, sift_host::SiftError> {
    if q.is_none_or(|query| query.command_type().0 != 1) {
        return Ok(false);
    }
    enter_lateral(2, [u64_p(q.as_ptr())])
}
pub fn sift_agg_is_lateral_arm_case(
    root: crate::pg::NodeOpt<'_>,
    cx: crate::pg::NodeOpt<'_>,
) -> Result<bool, sift_host::SiftError> {
    let (Some(root), Some(cx)) = (root, cx) else {
        return Ok(false);
    };
    enter_lateral(3, [u64_p(root.as_ptr()), u64_p(cx.as_ptr())])
}
pub unsafe extern "C" fn sift_agg_short_mutator(
    n: *mut c_void,
    mutator: crate::plan::host::pg::Mutator,
    ctx: *mut c_void,
    root: *const sift_abi::HostPlannerInfo,
    in_short: *mut c_int,
) -> *mut c_void {
    unsafe {
        run_pg(ptr::null_mut(), || {
            let in_short_cell = in_short.cast::<core::cell::Cell<c_int>>().as_ref();
            let init_s = in_short_cell.map_or(0, |c| c.get() as u32 as u64);
            let _ext = PlanRestHost::bind(|op, a, b, c, u, i, _| {
                let a_r = PgRef::from_raw(crate::pg::node_ptr(a));
                lu_ext_dispatch(Some(mutator), borrow_node(ctx), in_short_cell, op, a_r, b, c, u, i)
            });
            let host = PlanRestHost::new(&_ext);
            let mut out = [0u64; 1];
            dispatch_entry(4, &host, &[u64_p(n), u64_p(root), init_s], &mut out)?;
            Ok(crate::pg::node_ptr(out[0]).cast())
        })
    }
}
