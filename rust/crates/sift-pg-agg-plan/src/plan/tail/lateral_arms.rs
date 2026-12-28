#![cfg(feature = "host-pg")]
use crate::ile::safety_pred::agg_op_strategy;
use crate::plan::abi::rewrite::{
    AGG_CMP_NE, REWRITE_TAG_AGGREF as TAG_AGGREF, REWRITE_TAG_ARRAY_EXPR as TAG_ARRAY_EXPR,
    REWRITE_TAG_BOOL_TEST as TAG_BOOL_TEST, REWRITE_TAG_CASE_EXPR as TAG_CASE_EXPR,
    REWRITE_TAG_COALESCE as TAG_COALESCE, REWRITE_TAG_DISTINCT_EXPR as TAG_DISTINCT_EXPR,
    REWRITE_TAG_JSON_EXPR as TAG_JSON_EXPR, REWRITE_TAG_LIST as TAG_LIST,
    REWRITE_TAG_PARAM as TAG_PARAM, REWRITE_TAG_PHV as TAG_PHV, REWRITE_TAG_RELABEL as TAG_RELABEL,
    REWRITE_TAG_ROW_CMP as TAG_ROW_CMP, REWRITE_TAG_SUBLINK as TAG_SUBLINK,
    REWRITE_TAG_SUBPLAN as TAG_SUBPLAN, REWRITE_TAG_VAR as TAG_VAR,
    REWRITE_TAG_WINDOW_FUNC as TAG_WINDOW_FUNC, TAG_BOOL_EXPR, TAG_CASE_WHEN, TAG_COERCE_IO,
    TAG_FUNC_EXPR, TAG_MINMAX_EXPR, TAG_NULL_TEST, TAG_OPER_EXPR,
};
use crate::plan::bridge::ast_helpers::{
    CollectUnionArmsImplArgs, collect_union_arms_impl, query_is_simple_arm_impl,
    single_rel_query_impl,
};
use crate::plan::bridge::pg::{
    bms_add_member, bms_free, bms_is_member, copy_object, cstr_eq, expr_kids, expr_replace_kids,
    expr_type_mod_coll, lappend, list_free, list_len, list_make1, list_make1_int, list_make1_oid,
    list_member, list_nth, list_nth_int, list_nth_oid, list_to_vec, make_alias, make_andclause,
    make_int4_const, make_orclause, make_string_node, make_tlist_entry, make_var, rt_fetch, run_pg,
    tag_of, vec_to_list,
};
use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::consts::F_UNNEST_ANYARRAY;
use crate::plan::cte::exports::sift_agg_lateral_raising_ok;
use crate::plan::host::client::read;
use crate::plan::host::fields;
use crate::plan::host::invoke;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing;
use crate::plan::host::snapshot;
use crate::plan::join::pg::u64_p;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::{FIRST_NORMAL_OID, INT4OID};
use sift_host::SiftError;
use sift_planner::plan_rewrites::dispatch_entry;
fn mask_uncond_mut(
    n: *mut sift_abi::PgNode,
    uncond: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    if list_member(uncond, n)? {
        return make_var(1, 1, expr_type_mod_coll(n)?.0, -1, 0, 0);
    }
    let kids = expr_kids(n, true)?;
    let mut nkids = sift_host::StackVec::<u64, 16>::with_capacity(kids.len());
    for k in kids {
        nkids.push(mask_uncond_mut(
            k as usize as *mut sift_abi::PgNode,
            uncond,
        )?);
    }
    expr_replace_kids(n, &nkids)
}
fn lu_tag_info(a: *mut sift_abi::PgNode) -> Result<[u64; 4], SiftError> {
    if a.is_null() {
        return Ok([0; 4]);
    }
    Ok(match tag_of(a) {
        TAG_OPER_EXPR => [
            3,
            read::op_no(a),
            crate::plan::host::client::fd_get(a, fields::FD_OPEXPR_ARGS),
            0,
        ],
        TAG_DISTINCT_EXPR => {
            let [op, _, args, _] = nodes::comparison(a);
            [4, op, args, 0]
        }
        TAG_FUNC_EXPR => [
            5,
            read::func_id(a),
            crate::plan::host::client::fd_get(a, fields::FD_FUNCEXPR_ARGS),
            0,
        ],
        TAG_BOOL_EXPR => [
            6,
            read::bool_op(a).min(2),
            crate::plan::host::client::fd_get(a, fields::FD_BOOLEXPR_ARGS),
            0,
        ],
        tag @ (TAG_COERCE_IO | TAG_RELABEL) => {
            let coerce = tag == TAG_COERCE_IO;
            let [arg, ty, _, _] = if coerce {
                nodes::coerce_io(a)
            } else {
                nodes::relabel(a)
            };
            [if coerce { 7 } else { 8 }, ty, arg, 0]
        }
        TAG_NULL_TEST => [
            9,
            u64::from(read::null_test(a) != 0),
            crate::plan::host::client::fd_get(a, fields::FD_NULLTEST_ARG),
            0,
        ],
        TAG_VAR => [12, read::var_type(a), 0, 0],
        TAG_CASE_EXPR => [1, u64::from(expr_type_mod_coll(a)?.0), 0, 0],
        TAG_CASE_WHEN => {
            let w = nodes::case_when(a);
            [2, 0, w[0], w[1]]
        }
        TAG_LIST => [10, 0, 0, 0],
        TAG_BOOL_TEST => [
            11,
            0,
            crate::plan::host::client::fd_get(a, fields::FD_BOOLEANTEST_ARG),
            0,
        ],
        _ => [0; 4],
    })
}
fn lu_rebuild_node(
    c: i32,
    a: *mut sift_abi::PgNode,
    b: u64,
    in_u64: &[u64],
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let copy = |kind| crate::plan::host::pg::make_or_copy(kind, a).map(|node| node);
    match c {
        2 => {
            let cx = {
                let nd = copy(11)?;
                set::case_results(nd, in_u64[0], in_u64[1]);
                nd
            };
            let mut args = ptr::null_mut::<sift_abi::PgNode>();
            for (idx, w) in list_to_vec(nodes::case_expr(cx)[1] as usize as *mut PgList)?
                .into_iter()
                .enumerate()
            {
                let nw = crate::plan::host::pg::make_or_copy(12, w as *mut _)?;
                set::when_results(nw, in_u64[2 + idx * 2], in_u64[3 + idx * 2]);
                args = (lappend(args.cast(), nw as usize as u64)?).cast();
            }
            set::case_args(cx, args.cast());
            Ok(cx)
        }
        3 => {
            let nd = copy(13)?;
            set::coalesce_args(nd, b as usize as *mut sift_abi::PgNode);
            Ok(nd)
        }
        5 => {
            let nd = copy(14)?;
            set::boolean_args(nd, b);
            Ok(nd)
        }
        6 => {
            let nd = copy(15)?;
            set::row_args(nd, in_u64[0], in_u64[1]);
            Ok(nd)
        }
        7 => {
            let je = {
                let nd = copy(16)?;
                set::json_input(nd, in_u64[0], in_u64[1]);
                nd
            };
            let jb = nodes::json_defaults(a);
            let oe = if jb[0] != 0 {
                let n = crate::plan::host::pg::make_or_copy(17, ptr::null_mut())?;
                set::behavior_expr(n, in_u64[3]);
                n
            } else {
                ptr::null_mut::<sift_abi::PgNode>().cast()
            };
            set::json_defaults(je, in_u64[2], oe);
            if jb[2] != 0 {
                let n = crate::plan::host::pg::make_or_copy(17, ptr::null_mut())?;
                set::behavior_expr(n, in_u64[4]);
                set::json_error(je, n);
            }
            Ok(je)
        }
        _ => Ok(ptr::null_mut()),
    }
}
fn lu_ext_dispatch(
    short_fn: *mut sift_abi::PgNode,
    short_ctx: *mut sift_abi::PgNode,
    in_short: *mut c_int,
    op: u32,
    a: *mut sift_abi::PgNode,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        200 => {
            let limits = snapshot::expression_limits();
            out[0] = limits.union_arms;
            out[1] = limits.union_distinct;
        }
        201 => {
            let s0 = nodes::set_operation(b as usize as *mut sift_abi::PgNode);
            let s1 = nodes::set_columns(b as usize as *mut sift_abi::PgNode);
            let want_all = ((s0[0] >> 8) & 1) != 0;
            let mut refs = ptr::null_mut::<sift_abi::PgNode>();
            let mut ok = collect_union_arms_impl(CollectUnionArmsImplArgs {
                sq: a,
                node: read::query_set_operations(a).cast(),
                want_all: want_all,
                rej_sb: true,
                max_arms: c,
                arm_ok_fn: ptr::null_mut(),
                arm_ok_arg: ptr::null_mut(),
                refs: unsafe { &mut *(&raw mut refs).cast() },
            })?;
            if ok {
                let rt = read::query_rtable(a).cast::<c_void>();
                for rf in list_to_vec(refs.cast())? {
                    let sub = nodes::rte_source(
                        rt_fetch(
                            read::range_index(rf as usize as *mut sift_abi::PgNode) as u32,
                            rt.cast(),
                        )?
                        .cast(),
                    )[0] as usize as *mut sift_abi::PgNode;
                    let jt = nodes::from(read::query_jointree(sub).cast());
                    if !query_is_simple_arm_impl(sub, false, false)
                        || jt[0] != 0
                        || jt[1] != 0
                        || throwing::volatile(read::query_target_list(sub).cast())? != 0
                    {
                        ok = false;
                        break;
                    }
                }
            }
            out = [
                u64::from(ok),
                (refs) as usize as u64,
                u64::from(want_all)
                    | ((list_len(s0[3] as usize as *mut sift_abi::PgNode) as u64) << 32),
                list_len(s1[2] as usize as *mut sift_abi::PgNode) as u64,
            ];
        }
        203 => {
            let s0 = nodes::set_operation(b as usize as *mut sift_abi::PgNode);
            let s1 = nodes::set_columns(b as usize as *mut sift_abi::PgNode);
            let nty = list_len(s0[3] as usize as *mut sift_abi::PgNode);
            let mut ti = 0i32;
            let mut cols = ptr::null_mut::<sift_abi::PgNode>();
            let mut failed = false;
            for te in list_to_vec(read::query_target_list(a))? {
                let t = nodes::target_entry(te);
                if (t[2] >> 32) != 0 {
                    continue;
                }
                if ti >= nty {
                    failed = true;
                    break;
                }
                let e = copy_object(t[0] as usize as *mut sift_abi::PgNode)?;
                let _ = throwing::increment_levels(e, (-1i64) as u64, 1)?;
                let et = expr_type_mod_coll(e as usize as *mut sift_abi::PgNode)?.0;
                let tty = list_nth_oid(s0[3], ti)?;
                let ttm = list_nth_int(s1[0] as usize as *mut sift_abi::PgNode, ti)?;
                let ce = throwing::coerce(e, u64::from(et), u64::from(tty), ttm as i64 as u64, 0)?;
                if ce == 0 {
                    failed = true;
                    break;
                }
                cols = lappend(cols.cast(), ce)?.cast();
                ti += 1;
            }
            out[0] = if !failed && ti == nty {
                (cols) as usize as u64
            } else {
                0
            };
        }
        204 => match c {
            0 => {
                let s1 = nodes::set_columns(a);
                out[0] = s1[1];
                out[1] = s1[2];
            }
            4 => {
                out[0] = nodes::set_operation(a)[3];
                out[1] = nodes::set_columns(a)[1];
            }
            1 => out[0] = nodes::sort_group(a as usize as u64)[1],
            _ => {
                let l = vec_to_list(in_u64)?;
                out[0] = if c == 2 {
                    (make_orclause(l)?) as usize as u64
                } else {
                    make_andclause(l)?
                };
            }
        },
        205 => {
            let vals = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
            set::rte_kind(vals, 5);
            let mut vlists = ptr::null_mut::<sift_abi::PgNode>();
            for k in 1..=in_u64[1] as i32 {
                vlists = (lappend(
                    vlists.cast(),
                    (list_make1(make_int4_const(k)? as usize as *mut sift_abi::PgNode)?) as usize
                        as u64,
                )?)
                .cast();
            }
            set::column_types(vals, list_make1_oid(INT4OID)?, list_make1_int(-1)?);
            set::column_values(vals, list_make1_oid(0)?, vlists.cast());
            set::eref(
                vals,
                make_alias(
                    b"arms",
                    list_make1(make_string_node(b"i")? as usize as *mut sift_abi::PgNode)?,
                )?,
            );
            set::rte_flags(vals, 0, 1);
            let mut names = Vec::new();
            if c == 1 {
                let cn = nodes::rte_alias(b as usize as *mut sift_abi::PgNode)[2] as usize
                    as *mut sift_abi::PgNode;
                names.push(nodes::string_value(list_nth(cn, 0)?.cast())[0]);
            } else {
                for te in list_to_vec(read::query_target_list(a))? {
                    let t = nodes::target_entry(te);
                    if (t[2] >> 32) == 0 {
                        names.push(t[3] as usize as *mut sift_abi::PgNode);
                    }
                }
            }
            let mut tl = ptr::null_mut::<sift_abi::PgNode>();
            for (col, &nm) in names.iter().enumerate() {
                tl = (lappend(
                    tl.cast(),
                    make_tlist_entry(in_u64[2 + col], (col + 1) as i16, nm, false)?,
                )?)
                .cast();
            }
            let nq = single_rel_query_impl(vals, ptr::null_mut(), in_u64[0], tl.cast())?;
            if c == 0 {
                set::source(nq, nodes::statement(a)[0]);
            }
            out[0] = nq as usize as u64;
        }
        206 => {
            let r0 = nodes::rte(a)[0];
            let funcs = nodes::rte_join(a)[1] as usize as *mut sift_abi::PgNode;
            let cn = nodes::rte_alias(a)[2] as usize as *mut sift_abi::PgNode;
            let fe = if list_len(funcs) == 1 {
                nodes::range_function(list_nth(funcs, 0)?.cast())[0]
            } else {
                ptr::null_mut::<sift_abi::PgNode>().cast()
            };
            let ar = if !fe.is_null()
                && tag_of(fe) == TAG_FUNC_EXPR
                && read::func_id(fe) as u32 == F_UNNEST_ANYARRAY
            {
                let a0 = list_nth((read::func_args(fe)).cast(), 0)?.cast::<c_void>();
                if tag_of(a0.cast()) == TAG_ARRAY_EXPR {
                    a0
                } else {
                    ptr::null_mut()
                }
            } else {
                ptr::null_mut()
            };
            if ((r0 >> 23) & 1) == 0 && list_len(cn) == 1 && !ar.is_null() {
                let a3 = nodes::arguments(ar.cast());
                if a3[2] == 0
                    && a3[0] != 0
                    && list_len(a3[0] as usize as *mut sift_abi::PgNode) <= c
                    && throwing::vars_at_level(ar.cast(), 0)? != 0
                    && throwing::volatile(ar.cast())? == 0
                    && throwing::returns_set(ar.cast())? == 0
                    && throwing::sublink(ar.cast())? == 0
                {
                    out = [1, a3[0], a3[1], u64::from(expr_type_mod_coll(fe)?.2)];
                }
            }
        }
        207 => {
            let mut r = ptr::null_mut::<sift_abi::PgNode>();
            for &m in in_i32 {
                r = bms_add_member(r.cast(), m)?.cast();
            }
            out[0] = invoke::bool_ptr_u32_ptr(
                sift_agg_lateral_raising_ok as *mut sift_abi::PgNode,
                a,
                c as u32 as u64,
                r.cast(),
            )?;
            bms_free(r.cast())?;
        }
        208 => {
            set::rte_kind(a, 2);
            set::subquery(a, b as usize as *mut sift_abi::PgNode);
            set::functions(a, 0, nodes::rte(a)[3]);
        }
        212 => {
            if c == 1 {
                out[0] = nodes::restriction(list_nth(a, 0)? as usize as u64)[0];
            } else {
                let rel = nodes::simple_rel(a, b);
                if !rel.is_null() {
                    let r0 = nodes::relation(rel.cast());
                    let ji = read::relopt_joininfo(rel).cast::<c_void>();
                    if r0[3] == 0 && list_len(ji.cast()) <= 1 {
                        let rte = catalog::planner_rte(b, a)?;
                        let rt4 = nodes::rte_alias(rte);
                        let no_alias = (rt4[0] >> 32) == 0;
                        let is_arms = no_alias
                            && cstr_eq(
                                rt4[3] as usize as *mut sift_abi::PgNode,
                                b"arms\0".as_ptr().cast_mut().cast::<c_void>().cast(),
                            );
                        out = [
                            1,
                            rte as usize as u64,
                            (ji) as usize as u64,
                            u64::from(is_arms),
                        ];
                    }
                }
            }
        }
        213 => {
            for ec in list_to_vec(read::planner_classes(a))? {
                if bms_is_member(
                    b as i32,
                    nodes::class_relids(ec as usize as *mut sift_abi::PgNode)[0].cast(),
                )? {
                    for em in list_to_vec(nodes::equivalence_class(ec)[3] as usize as *mut PgList)?
                    {
                        let e = nodes::member(em as usize as *mut sift_abi::PgNode)[0] as usize
                            as *mut sift_abi::PgNode;
                        if tag_of(e) == TAG_VAR && read::var_no(e) == b {
                            out[0] = 1;
                        }
                    }
                }
            }
        }
        214 => out = lu_tag_info(a)?,
        215 => {
            let e = nodes::operator(a);
            let opno = e[0] as u32;
            if list_len(e[3] as usize as *mut sift_abi::PgNode) == 2 && opno < FIRST_NORMAL_OID {
                let neg = catalog::operator_info(u64::from(opno))?[3] as u32;
                if neg != 0 {
                    let lt = expr_type_mod_coll(
                        list_nth(e[3] as usize as *mut sift_abi::PgNode, 0)?.cast(),
                    )?
                    .0;
                    let hj = catalog::operator_strategy(u64::from(neg), 0, u64::from(lt))?.3 != 0;
                    let ne = invoke::int_u32_u32(
                        agg_op_strategy as *mut sift_abi::PgNode,
                        u64::from(opno),
                        u64::from(lt),
                    )? as i64 as i32
                        == AGG_CMP_NE;
                    out[0] = u64::from(hj || ne);
                }
            }
        }
        216 => {
            if c == 2 {
                out = nodes::json_defaults(a);
            } else {
                match tag_of(a) {
                    TAG_SUBPLAN | TAG_SUBLINK | TAG_AGGREF | TAG_WINDOW_FUNC | TAG_PHV => {
                        out[0] = 1
                    }
                    TAG_CASE_EXPR => {
                        let ce = nodes::case_expr(a);
                        out = [2, ce[0], ce[1], ce[2]];
                    }
                    TAG_COALESCE => out = [3, nodes::arguments(a)[0], 0, 0],
                    TAG_MINMAX_EXPR => out[0] = 4,
                    TAG_BOOL_EXPR => {
                        let be = nodes::boolean(a);
                        if be[0] == 0 || be[0] == 1 {
                            out = [5, be[1], 0, 0];
                        }
                    }
                    TAG_ROW_CMP => {
                        let rc = nodes::row_compare(a);
                        out = [6, rc[2], rc[3], 0];
                    }
                    TAG_JSON_EXPR => {
                        let j = nodes::json_expr(a);
                        out = [
                            7,
                            (j[0]) as usize as u64,
                            (j[1]) as usize as u64,
                            (j[2]) as usize as u64,
                        ];
                    }
                    TAG_PARAM => out[0] = 8,
                    _ => {}
                }
            }
        }
        217 => {
            let uc = vec_to_list(in_u64)?;
            let masked = mask_uncond_mut(copy_object(a)? as usize as *mut sift_abi::PgNode, uc)?
                as usize as *mut sift_abi::PgNode;
            out[0] = u64::from(crate::ile::safety_pred::node_may_raise_impl(masked)?);
            list_free(uc)?;
        }
        218 => {
            if c != 0 && !in_short.is_null() {
                unsafe { *in_short += 1 };
            }
            let r = if b != 0 {
                invoke::mutate_expression(short_fn, a, short_ctx)
            } else {
                invoke::ptr_ptr_ptr(short_fn, a, short_ctx).map(|value| (value) as usize as u64)
            };
            if c != 0 && !in_short.is_null() {
                unsafe { *in_short -= 1 };
            }
            out[0] = r?;
        }
        219 => out[0] = u64_p(lu_rebuild_node(c, a, b, in_u64)?),
        _ => {}
    }
    Ok(out)
}
fn enter_lateral<const N: usize>(entry: u32, handles: [u64; N]) -> Result<bool, SiftError> {
    let host = PlanRestHost::new(&|op, a, b, c, u, i, _| {
        lu_ext_dispatch(
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            op,
            a as usize as *mut sift_abi::PgNode,
            b,
            c,
            u,
            i,
        )
    });
    let mut out = [0u64; 1];
    dispatch_entry(entry, &host, &handles, &mut out)?;
    Ok(out[0] != 0)
}
pub unsafe extern "C" fn sift_agg_lateral_union(q: *mut c_void) -> bool {
    if q.is_null() || (nodes::query(q.cast())[0] & 1) == 0 {
        return false;
    }
    unsafe { run_pg(false, || enter_lateral(2, [u64_p(q)])) }
}
pub unsafe extern "C" fn sift_agg_is_lateral_arm_case(
    root: *const sift_abi::HostPlannerInfo,
    cx: *const c_void,
) -> bool {
    if root.is_null() || cx.is_null() {
        return false;
    }
    unsafe { run_pg(false, || enter_lateral(3, [u64_p(root), u64_p(cx)])) }
}
pub unsafe extern "C" fn sift_agg_short_mutator(
    n: *mut c_void,
    fn_ptr: *mut c_void,
    ctx: *mut c_void,
    root: *const sift_abi::HostPlannerInfo,
    in_short: *mut c_int,
) -> *mut c_void {
    unsafe {
        run_pg(ptr::null_mut(), || {
            let init_s = if in_short.is_null() {
                0
            } else {
                *in_short as u32 as u64
            };
            let _ext = PlanRestHost::bind(|op, a, b, c, u, i, _| {
                lu_ext_dispatch(
                    fn_ptr.cast(),
                    ctx.cast(),
                    in_short,
                    op,
                    a as usize as *mut sift_abi::PgNode,
                    b,
                    c,
                    u,
                    i,
                )
            });
            let host = PlanRestHost::new(&_ext);
            let mut out = [0u64; 1];
            dispatch_entry(
                4,
                &host,
                &[u64_p(n), u64_p(root.cast_mut()), init_s],
                &mut out,
            )?;
            Ok((out[0] as usize as *mut sift_abi::PgNode).cast())
        })
    }
}
