use super::{p2u, u2p};
use crate::abi::consts::ARRAY_SUBLINK;
use crate::plan::host::client::{SiftApArgs, fd_get, fd_set, fd_set_batch, list_ptr};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::{host_op, new_node};
use crate::plan::host::inspect;
use crate::plan::host::pg_leaf;
use crate::plan::unnest::host::SiftUnPgReq;
use sift_host::SiftError;

fn ast_make_or_set(op: u32, r: &mut SiftUnPgReq) -> Result<(), SiftError> {
    let k = r.i32s[0];
    if op == 35 {
        match k {
            1 => {
                let sl = pg_leaf::make_or_copy(19, core::ptr::null_mut())?;
                fd_set_batch(
                    sl,
                    [
                        (FD_SUBLINK_SUBLINKTYPE, u64::from(ARRAY_SUBLINK)),
                        (FD_SUBLINK_SUBSELECT, p2u(r.p[1])),
                        (FD_SUBLINK_LOCATION, i64::from(r.i32s[1]) as u64),
                    ],
                );
                let sa = pg_leaf::make_or_copy(18, core::ptr::null_mut())?;
                let oc = pg_leaf::operator_info(u64::from(r.u32s[0]))?;
                let opfunc = oc.function;
                let lhs = pg_leaf::ast_copy(r.p[0])?;
                let args = pg_leaf::list2(lhs, sl)?;
                fd_set_batch(
                    sa,
                    [
                        (FD_SCALARARRAYOPEXPR_OPNO, u64::from(r.u32s[0])),
                        (FD_SCALARARRAYOPEXPR_OPFUNCID, opfunc),
                        (FD_SCALARARRAYOPEXPR_USEOR, 1),
                        (FD_SCALARARRAYOPEXPR_INPUTCOLLID, u64::from(r.u32s[1])),
                    ],
                );
                fd_set_batch(
                    sa,
                    [
                        (FD_SCALARARRAYOPEXPR_ARGS, p2u(args)),
                        (FD_SCALARARRAYOPEXPR_LOCATION, i64::from(r.i32s[1]) as u64),
                    ],
                );
                r.p[0] = sa;
            }
            2 => {
                let nt = new_node(
                    9,
                    [
                        (FD_NULLTEST_ARG, p2u(r.p[0])),
                        (FD_NULLTEST_NULLTESTTYPE, i64::from(r.i32s[1]) as u64),
                        (FD_NULLTEST_LOCATION, (-1i64) as u64),
                    ],
                )?;
                r.p[0] = nt;
            }
            3 => {
                let w = new_node(
                    12,
                    [
                        (FD_CASEWHEN_EXPR, p2u(r.p[0])),
                        (FD_CASEWHEN_RESULT, p2u(r.p[1])),
                    ],
                )?;
                let c = pg_leaf::make_or_copy(11, core::ptr::null_mut())?;
                let wl = pg_leaf::list1(w)?;
                fd_set_batch(
                    c,
                    [
                        (FD_CASEEXPR_CASETYPE, u64::from(r.u32s[0])),
                        (FD_CASEEXPR_ARGS, p2u(wl)),
                        (FD_CASEEXPR_DEFRESULT, p2u(r.p[2])),
                    ],
                );
                r.p[0] = c;
            }
            4 => {
                let rtr = pg_leaf::make_or_copy(3, core::ptr::null_mut())?;
                fd_set(rtr, FD_RANGETBLREF_RTINDEX, u64::from(r.u32s[0]));
                r.p[0] = rtr;
            }
            5 => {
                let rte = pg_leaf::make_or_copy(2, core::ptr::null_mut())?;
                fd_set_batch(
                    rte,
                    [
                        (FD_RANGETBLENTRY_RTEKIND, 1), // RTE_SUBQUERY
                        (FD_RANGETBLENTRY_ALIAS, p2u(r.p[0])),
                        (FD_RANGETBLENTRY_EREF, p2u(r.p[1])),
                        (FD_RANGETBLENTRY_LATERAL, 1),
                    ],
                );
                fd_set_batch(
                    rte,
                    [
                        (FD_RANGETBLENTRY_INFROMCL, 1),
                        (FD_RANGETBLENTRY_SUBQUERY, p2u(r.p[2])),
                    ],
                );
                r.p[0] = rte;
            }
            _ => {}
        }
        return Ok(());
    }
    match k {
        1 => {
            if (r.u32s[1] & 1) != 0 {
                fd_set(r.p[0], FD_VAR_VARNO, r.i32s[1] as u32 as u64);
            }
            if (r.u32s[1] & 2) != 0 {
                fd_set(r.p[0], FD_VAR_VARNOSYN, r.i32s[2] as u32 as u64);
            }
            if r.i32s[3] != 0 {
                let cur = fd_get(r.p[0], FD_VAR_VARLEVELSUP) as u32;
                fd_set(
                    r.p[0],
                    FD_VAR_VARLEVELSUP,
                    u64::from(cur.wrapping_add(r.i32s[3] as u32)),
                );
            }
            if r.i32s[4] == 1 {
                fd_set(r.p[0], FD_VAR_VARNULLINGRELS, 0);
            } else if r.i32s[4] == 2 {
                let cur = u2p(fd_get(r.p[0], FD_VAR_VARNULLINGRELS));
                let nw = pg_leaf::bms_del_member(cur, i64::from(r.u32s[0] as i32))?;
                fd_set(r.p[0], FD_VAR_VARNULLINGRELS, p2u(nw));
            }
        }
        2 => {
            if r.u32s[0] > 0 {
                let cur = u2p(fd_get(r.p[0], FD_PLACEHOLDERVAR_PHNULLINGRELS));
                let nw = pg_leaf::bms_del_member(cur, i64::from(r.u32s[0] as i32))?;
                fd_set(r.p[0], FD_PLACEHOLDERVAR_PHNULLINGRELS, p2u(nw));
            }
            if !r.p[1].is_null() {
                fd_set(r.p[0], FD_PLACEHOLDERVAR_PHEXPR, p2u(r.p[1]));
            }
        }
        3 => {
            if r.u32s[0] != 0 {
                fd_set(r.p[0], FD_OPEXPR_OPNO, u64::from(r.u32s[0]));
            }
            if r.u32s[1] != 0 {
                fd_set(r.p[0], FD_OPEXPR_OPFUNCID, u64::from(r.u32s[1]));
            }
            if !r.p[1].is_null() {
                fd_set(r.p[0], FD_OPEXPR_ARGS, p2u(r.p[1]));
            }
        }
        4 => {
            let args = u2p(fd_get(r.p[0], FD_SCALARARRAYOPEXPR_ARGS));
            crate::plan::host::client::list_replace(args, 0, r.p[1]);
        }
        5 => fd_set(r.p[0], FD_BOOLEXPR_ARGS, p2u(r.p[1])),
        6 => fd_set(r.p[0], FD_NULLTEST_ARG, p2u(r.p[1])),
        7 => {
            fd_set(r.p[0], FD_AGGREF_AGGFILTER, p2u(r.p[1]));
            if !r.p[2].is_null() {
                let args = u2p(fd_get(r.p[0], FD_AGGREF_ARGS));
                let tle = u2p(list_ptr(args, 0));
                fd_set(tle, FD_TARGETENTRY_EXPR, p2u(r.p[2]));
            }
        }
        8 => {
            for (flag, field, value) in [
                (1, FD_QUERY_JOINTREE, p2u(r.p[1])),
                (2, FD_QUERY_HASSUBLINKS, u64::from(r.i32s[2] != 0)),
                (4, FD_QUERY_TARGETLIST, p2u(r.p[2])),
                (8, FD_QUERY_LIMITCOUNT, p2u(r.p[3])),
            ] {
                if r.i32s[1] & flag != 0 {
                    fd_set(r.p[0], field, value);
                }
            }
            if (r.i32s[1] & 16) != 0 {
                let jt = u2p(fd_get(r.p[0], FD_QUERY_JOINTREE));
                fd_set(jt, FD_FROMEXPR_QUALS, p2u(r.p[4]));
            }
        }
        9 => {
            if (r.i32s[1] & 1) != 0 {
                fd_set(r.p[0], FD_RANGETBLENTRY_INFROMCL, u64::from(r.i32s[2] != 0));
            }
            if (r.i32s[1] & 2) != 0 {
                fd_set(
                    r.p[0],
                    FD_RANGETBLENTRY_PERMINFOINDEX,
                    r.i32s[3] as u32 as u64,
                );
            }
            if (r.i32s[1] & 4) != 0 {
                fd_set(r.p[0], FD_RANGETBLENTRY_JOINTYPE, r.i32s[4] as u32 as u64);
            }
        }
        10 => fd_set(r.p[0], FD_JOINEXPR_QUALS, p2u(r.p[1])),
        11 => {
            let args = u2p(fd_get(r.p[0], FD_OPEXPR_ARGS));
            crate::plan::host::client::list_replace(args, 0, r.p[1]);
        }
        _ => {}
    }
    Ok(())
}

pub fn ast_op(op: u32, mut r: SiftUnPgReq) -> Result<SiftUnPgReq, SiftError> {
    match op {
        1 => r.u64s[0] = pg_leaf::ast_equal(r.p[0], r.p[1])?,
        2 => r.p[0] = pg_leaf::ast_copy(r.p[0])?,
        3..=6 => {
            let a = pg_leaf::expression_info(r.p[0])?;
            r.u64s[0] = match op {
                3 => a.ty,
                4 => a.typmod as u64,
                5 => a.collation,
                _ => a.input_collation,
            };
        }
        7 | 8 => r.p[0] = pg_leaf::ast_strip_relabel(r.p[0]),
        9 => r.p[0] = pg_leaf::ast_func_args(r.p[0])?,
        10 | 11 => {
            let [first, second, ..] = r.u32s;
            let [index, modifier, ..] = r.i32s;
            r.p[0] = if op == 10 {
                pg_leaf::make_var(
                    first.into(),
                    index.into(),
                    second.into(),
                    modifier.into(),
                    r.u32s[2].into(),
                    r.u32s[3].into(),
                )?
            } else {
                pg_leaf::make_const(
                    first.into(),
                    index.into(),
                    second.into(),
                    modifier.into(),
                    r.u64s[0],
                    u64::from(r.i32s[2] != 0),
                    u64::from(r.i32s[3] != 0),
                )?
            };
        }
        12 => {
            r.p[0] = pg_leaf::bool_const(u64::from(r.i32s[0] != 0), u64::from(r.i32s[1] != 0))?;
        }
        13 => {
            r.p[0] = pg_leaf::null_const(
                u64::from(r.u32s[0]),
                i64::from(r.i32s[0]),
                u64::from(r.u32s[1]),
            )?;
        }
        14 => {
            r.p[0] = pg_leaf::bool_expr(i64::from(r.i32s[0]), r.p[0], i64::from(r.i32s[1]))?;
        }
        15 => {
            r.p[0] = pg_leaf::make_op(
                u64::from(r.u32s[0]),
                u64::from(r.u32s[1]),
                u64::from(r.i32s[0] != 0),
                r.p[0],
                r.p[1],
                u64::from(r.u32s[2]),
                u64::from(r.u32s[3]),
                i64::from(r.i32s[1]),
            )?;
        }
        16 => r.p[0] = pg_leaf::ast_ands_implicit(r.p[0])?,
        17 => r.p[0] = pg_leaf::ast_ands_explicit(r.p[0])?,
        18 => {
            r.p[0] = pg_leaf::from_expr(r.p[0], r.p[1])?;
        }
        19 => {
            r.p[0] = pg_leaf::target_entry(
                r.p[0],
                i64::from(r.i32s[0]),
                r.p[1],
                0,
                i64::from(r.i32s[1]),
            )?;
        }
        20 => {
            r.p[0] = pg_leaf::make_string(r.p[0], 1)?;
        }
        21 => r.p[0] = pg_leaf::ast_var_clause(r.p[0], i64::from(r.i32s[0]))?,
        22 => r.p[0] = pg_leaf::ast_varnos(r.p[1], r.p[0])?,
        23 => r.p[0] = pg_leaf::ast_varnos_at_level(r.p[1], r.p[0], i64::from(r.i32s[0]))?,
        24 => r.p[0] = pg_leaf::ast_tle_by_resno(r.p[0], i64::from(r.i32s[0])),
        25 => {
            pg_leaf::ast_change_vars(
                r.p[0],
                u64::from(r.u32s[0]),
                u64::from(r.u32s[1]),
                i64::from(r.i32s[0]),
            )?;
        }
        26 => {
            pg_leaf::ast_fix_ops(r.p[0])?;
        }
        27 => r.u64s[0] = pg_leaf::ast_volatile(r.p[0])?,
        28 => r.u64s[0] = pg_leaf::ast_subplans(r.p[0])?,
        29 => r.u64s[0] = pg_leaf::ast_agg(r.p[0])?,
        30 => r.u64s[0] = pg_leaf::ast_window(r.p[0])?,
        31 => r.u64s[0] = pg_leaf::ast_sublink(r.p[0])?,
        32 => r.p[0] = pg_leaf::walk_expr_children(r.p[0])?,
        33 => {
            r.p[0] = match r.i32s[0] {
                0 => pg_leaf::mutate_expr(r.p[0], r.p[1], r.p[2])?,
                1 => pg_leaf::mutate_query(r.p[0], r.p[1], r.p[2], r.i32s[1])?,
                _ => pg_leaf::short_mutate(r.p[0], r.p[1], r.p[2], r.p[3], r.p[4])?,
            }
        }
        34 => {
            r.u64s[0] = if r.i32s[0] == 0 {
                pg_leaf::walk_expr(r.p[0], r.p[1], r.p[2])?
            } else {
                pg_leaf::walk_query(r.p[0], r.p[1], r.p[2], r.i32s[1])?
            }
        }
        35 | 36 => ast_make_or_set(op, &mut r)?,
        37 => {
            pg_leaf::ast_check_stack()?;
        }
        38 => {
            let out = pg_leaf::ast_expand_rte(r.p[0], i64::from(r.i32s[0]))?;
            r.p[0] = out.names;
            r.p[1] = out.columns;
        }
        _ => r.p[0] = pg_leaf::ast_permissions(r.p[0], r.p[1])?,
    }
    Ok(r)
}

pub fn cat_op(op: u32, mut r: SiftUnPgReq) -> Result<SiftUnPgReq, SiftError> {
    let mut a = SiftApArgs::default();
    match op {
        1 => r.u64s[0] = pg_leaf::type_base(r.u32s[0])?,
        2 => r.u64s[0] = pg_leaf::type_element(r.u32s[0])?,
        3 => r.u64s[0] = pg_leaf::type_array(r.u32s[0])?,
        4..=6 | 8 | 11 => {
            let a = pg_leaf::operator_info(u64::from(r.u32s[0]))?;
            match op {
                4 => r.u64s[0] = a.function,
                5 => r.u64s[0] = a.commutator,
                6 => r.u64s[0] = a.negator,
                8 => r.p[0] = a.name,
                _ => r.u64s[0] = a.strict,
            }
        }
        7 | 12 | 13 => {
            let a = pg_leaf::function_info(u64::from(r.u32s[0]))?;
            r.u64s[0] = match op {
                7 => a.result_type,
                12 => a.strict,
                _ => a.volatility as u8 as i8 as i64 as u64,
            };
        }
        9 => r.u64s[0] = pg_leaf::deterministic(r.u32s[0])?,
        10 => {
            let a = pg_leaf::join_support(u64::from(r.u32s[0]), u64::from(r.u32s[1]))?;
            r.u64s[0] = (a.flags >> 1) & 1;
        }
        14 => {
            let a = pg_leaf::type_layout(r.u32s[0])?;
            r = SiftUnPgReq::default();
            r.i32s[0] = a.len as i32;
            r.i32s[1] = a.byval as i32;
            r.i32s[2] = a.align as i32;
        }
        15 | 16 => {
            let a = pg_leaf::type_cache(u64::from(r.u32s[0]), if op == 15 { 1 } else { 0x200 })?;
            r.u64s[0] = if op == 15 { a.eq } else { a.btree_family };
        }
        17 => {
            let a = pg_leaf::btree_class(r.u32s[0])?;
            let opc = a;
            let a = pg_leaf::opclass_family(opc as u32)?;
            r.u64s[0] = a;
        }
        18 => r.u64s[0] = pg_leaf::btree_family(r.u32s[0])?,
        19 => r.u64s[0] = pg_leaf::operator_strategy(u64::from(r.u32s[0]), u64::from(r.u32s[1]))?,
        20 => {
            let a = pg_leaf::family_member(
                u64::from(r.u32s[0]),
                u64::from(r.u32s[1]),
                u64::from(r.u32s[2]),
                i64::from(r.i32s[0]),
            )?;
            r.u64s[0] = a;
        }
        21 => {
            let a = pg_leaf::attribute_layout(u64::from(r.u32s[0]), i64::from(r.i32s[0]))?;
            r.u32s[0] = a.ty as u32;
            r.i32s[0] = a.typmod as i32;
            r.u32s[1] = a.collation as u32;
        }
        22 => {
            let a =
                pg_leaf::lookup_operator(u64::from(r.u32s[0]), u64::from(r.u32s[1]), 1, r.p[0])?;
            r.u64s[0] = a;
        }
        23 => r.f64s[0] = pg_leaf::page_costs(u64::from(r.u32s[0]))?.random,
        24 => r.u64s[0] = pg_leaf::has_subclass(u64::from(r.u32s[0]))?,
        25 => {
            let relation_info = inspect::relation_info(r.p[0]);
            r.u64s[0] = relation_info.oid;
        }
        26 => {
            let a = pg_leaf::index_predicate(r.p[0])?;
            r.p[0] = a;
        }
        27 => r.p[0] = crate::plan::host::inlines::sift_op_strategies(u64::from(r.u32s[0]))?,
        28 => {
            let settings = crate::plan::host::snapshot::plan_limits();
            r.u64s[0] = settings.in_elems;
        }
        29 => {
            let settings = crate::plan::host::snapshot::planner_settings();
            r = SiftUnPgReq::default();
            r.f64s[..2].copy_from_slice(&[settings.operator_cost, settings.tuple_cost]);
            r.i64s[0] = settings.work_mem;
            r.u32s[0] = (u32::from((settings.flags & 8) != 0))
                | (u32::from((settings.flags & 128) != 0) << 1);
        }
        30 => {
            let a = pg_leaf::clamp_rows(r.f64s[0])?;
            r.f64s[0] = a;
        }
        31 => {
            let a = pg_leaf::qual_cost(r.p[0], r.p[1], 0)?;
            r = SiftUnPgReq::default();
            r.f64s[..2].copy_from_slice(&[a.startup, a.per_tuple]);
        }
        32 => {
            let a = pg_leaf::clauselist_selectivity(
                r.p[0],
                r.p[1],
                i64::from(r.i32s[0]),
                i64::from(r.i32s[1]),
                core::ptr::null_mut(),
            )?;
            r.f64s[0] = a;
        }
        33 => {
            let a = pg_leaf::variable_stats(r.p[0], r.p[1], 1, r.f64s[0])?;
            r.f64s[0] = a.value;
        }
        34..=36 => {
            a.u[0] = 12;
            a.u[1] = match op {
                34 => 58,
                35 => 59,
                _ => 60,
            };
            host_op!(
                a,
                unnest_plan,
                u[2] = [u64::from(r.u32s[0])],
                p = [r.p[0], r.p[1]]
            )?;
            r.u64s[0] = a.u[0];
        }
        _ => {}
    }
    Ok(r)
}
