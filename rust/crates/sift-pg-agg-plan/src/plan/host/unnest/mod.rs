#[cfg(feature = "host-pg")]
pub mod ops;
#[cfg(feature = "host-pg")]
pub mod plan_exec;
pub use crate::pg::p2u;
use crate::pg::{opt_abi, planner_node, planner_operator, required_node};
use crate::plan::fields::{Child, child, field, typed};

use crate::plan::host::client::{list_length, list_node, node_tags, read};
use crate::plan::host::inspect;
pub use crate::plan::host::join::u2p;
use crate::plan::unnest::host::SiftUnPgNode;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg as pg_type;
fn fill<T: sift_pg_base::pg::nodes::PgNodeType>(
    n: crate::pg::NodeOpt<'_>,
    out: &mut SiftUnPgNode,
    tag: u16,
    f: impl FnOnce(PgRef<'_, T>, &mut SiftUnPgNode),
) {
    out.tag = tag;
    if let Some(node) = typed::<T>(n) {
        f(node, out);
    }
}
fn inspect_plan_or_state(n: crate::pg::NodeOpt<'_>, hint: u32, plan_tag: u8, out: &mut SiftUnPgNode) {
    let plan_sk = match plan_tag {
        17 => 1,
        18 => 2,
        19 => 3,
        25 => 4,
        3 => 5,
        30 => 6,
        8 => 7,
        7 => 8,
        5 => 9,
        20 => 10,
        _ => 0,
    };
    let state_sk = match plan_tag {
        34 => 1,
        35 => 2,
        36 => 3,
        37 => 4,
        38 => 5,
        39 | 40 => 6,
        _ => 0,
    };
    if hint == 1 || plan_sk != 0 {
        let cost = crate::plan::fields::typed::<pg_type::Plan>(n).map_or(0, |v| v.total_cost().to_bits() as u64);
        let n_plan = crate::plan::fields::typed::<pg_type::Plan>(n);
        let tl = n_plan.and_then(|v| Child::node_opt(v.targetlist())).as_ptr();
        let ql = n_plan.and_then(|v| Child::node_opt(v.qual())).as_ptr();
        let a1 = match plan_sk {
            1..=4 | 8 => field!(&n.as_ptr(), Scan, scanrelid) as i32,
            5 => field!(&n.as_ptr(), Join, jointype.0) as i32,
            6 => field!(&n.as_ptr(), Limit, limit_option.0) as i32,
            _ => 0,
        };
        let p2 = match plan_sk {
            2 => child!(n, IndexScan, indexqualorig).as_ptr(),
            3 => {
                let n_index_only_scan = typed::<pg_type::IndexOnlyScan>(n);
                let rc = n_index_only_scan.and_then(|v| Child::node_opt(v.recheckqual())).as_ptr() as u64;
                let iq = n_index_only_scan.and_then(|v| Child::node_opt(v.indexqual())).as_ptr() as u64;
                u2p(if rc != 0 { rc } else { iq })
            }
            4 => child!(n, BitmapHeapScan, bitmapqualorig).as_ptr(),
            5 => child!(n, NestLoop, nest_params).as_ptr(),
            6 => child!(n, Limit, limit_count).as_ptr(),
            7 => child!(n, Result, resconstantqual).as_ptr(),
            _ => ptr::null_mut(),
        };
        let p3 = match plan_sk {
            3 => child!(n, IndexOnlyScan, indextlist).as_ptr(),
            5 => child!(n, Join, joinqual).as_ptr(),
            6 => child!(n, Limit, limit_offset).as_ptr(),
            _ => ptr::null_mut(),
        };
        out.tag = 42;
        out.f64 = f64::from_bits(cost);
        pack!(out, i32s = [plan_sk, a1]);
        pack!(out, ptrs = [tl, ql, p2, p3]);
    } else if hint == 2 || state_sk != 0 {
        let n_plan_state = typed::<pg_type::PlanState>(n);
        let pl = n_plan_state.and_then(|v| Child::node_opt(v.plan())).as_ptr();
        let lt = n_plan_state.and_then(|v| Child::node_opt(v.lefttree())).as_ptr();
        let rt = n_plan_state.and_then(|v| Child::node_opt(v.righttree())).as_ptr();
        let p3 = match state_sk {
            1 => child!(n, SubqueryScanState, subplan).as_ptr(),
            2 => {
                let cps = child!(n, CustomScanState, custom_ps).as_ptr();
                if !cps.is_null() { list_node(cps.cast(), 0).cast() } else { ptr::null_mut() }
            }
            _ => ptr::null_mut(),
        };
        let p4 = match state_sk {
            3 | 4 | 6 => field!(n, ScanState, ss_current_relation).cast(),
            _ => ptr::null_mut(),
        };
        let p5 = if (3..=5).contains(&state_sk) {
            u2p(crate::plan::s1::exec::records::index_relation(n))
        } else {
            ptr::null_mut()
        };
        out.tag = 43;
        out.i32s[0] = state_sk;
        pack!(out, ptrs = [pl, lt, rt, p3, p4, p5]);
    } else {
        out.tag = 44;
    }
}
pub fn node_inspect_hint(n: crate::pg::NodeOpt<'_>, hint: u32) -> Result<SiftUnPgNode, SiftError> {
    let mut out = SiftUnPgNode::default();
    if n.is_none() {
        return Ok(out);
    }
    let (_, ast_tag, plan_tag, _, _) = node_tags(n.as_ptr().cast_const(), false);
    if hint != 0 {
        inspect_plan_or_state(opt_abi(n), hint, plan_tag, &mut out);
        return Ok(out);
    }
    let nu = n.as_ptr();
    match ast_tag {
        6 => {
            out.tag = 1;
            out.i32s[0] = read::var_no(nu) as i32;
            out.i32s[1] = read::var_attno(nu) as i32;
            out.i32s[2] = read::var_levelsup(nu) as i32;
            out.i32s[3] = read::var_typmod(nu) as i32;
            out.u32s[0] = read::var_type(nu) as u32;
            out.u32s[1] = read::var_collid(nu) as u32;
            out.ptrs[0] = read::var_nulling(nu);
        }
        7 => {
            let node = planner_node(&nu);
            out.tag = 2;
            out.i32s[0] = read::const_typmod(node) as i32;
            out.i32s[1] = read::const_len(node) as i32;
            out.i32s[2] = read::const_isnull(node) as i32;
            out.i32s[3] = read::const_byval(node) as i32;
            out.u32s[0] = read::const_type(node) as u32;
            out.u32s[1] = read::const_collid(node) as u32;
            out.u64s[0] = read::const_value(node);
        }
        8 => fill::<pg_type::Param>(opt_abi(n), &mut out, 3, |p, o| {
            pack!(
                o,
                i32s = [p.paramkind().0 as i32, p.paramid(), p.paramtypmod()],
                u32s = [p.paramtype(), p.paramcollid()]
            );
        }),
        9 => {
            out.tag = 4;
            out.i32s[0] = planner_operator(&nu).map_or(0, |v| v.location() as i32);
            out.u32s[0] = read::op_no(nu) as u32;
            out.u32s[1] = read::op_funcid(nu) as u32;
            out.u32s[2] = read::op_resulttype(nu) as u32;
            out.u32s[3] = read::op_inputcollid(nu) as u32;
            out.ptrs[0] = read::op_args(nu).cast();
        }
        10 => {
            let node = planner_node(&nu);
            out.tag = 5;
            out.i32s[0] = field!(&nu, FuncExpr, funcformat.0) as i32;
            out.i32s[1] = u64::from(field!(&nu, FuncExpr, funcvariadic)) as i32;
            out.i32s[2] = field!(&nu, FuncExpr, location) as i32;
            out.u32s[0] = read::func_id(node) as u32;
            out.u32s[1] = read::func_resulttype(node) as u32;
            out.u32s[2] = read::func_inputcollid(node) as u32;
            out.ptrs[0] = read::func_args(node).cast();
        }
        11..=13 => {
            let (tag, kind, row, location, arg) = match ast_tag {
                12 => {
                    let expr = required_node::<sift_pg_sys::pg::BoolExpr>(&nu)?;
                    (6, expr.boolop().0, None, expr.location(), expr.args().as_ptr().cast())
                }
                11 => {
                    let test = required_node::<sift_pg_sys::pg::NullTest>(&nu)?;
                    (7, test.nulltesttype().0, Some(test.argisrow()), test.location(), test.arg().as_ptr().cast())
                }
                _ => {
                    let test = required_node::<sift_pg_sys::pg::BooleanTest>(&nu)?;
                    (8, test.booltesttype().0, None, test.location(), test.arg().as_ptr().cast())
                }
            };
            out.tag = tag;
            out.i32s[0] = kind as i32;
            if let Some(row) = row {
                out.i32s[1] = i32::from(row);
                out.i32s[2] = location;
            } else {
                out.i32s[1] = location;
            }
            out.ptrs[0] = arg;
        }
        30 => fill::<pg_type::CaseExpr>(opt_abi(n), &mut out, 9, |c, o| {
            o.i32s[0] = c.location();
            pack!(
                o,
                u32s = [c.casetype(), c.casecollid()],
                ptrs = [c.arg().as_ptr(), c.args().as_ptr().cast(), c.defresult().as_ptr()]
            );
        }),
        31 => fill::<pg_type::CaseWhen>(opt_abi(n), &mut out, 10, |w, o| {
            pack!(o, ptrs = [w.expr().as_ptr(), w.result().as_ptr()]);
        }),
        32 => out.tag = 11,
        14 => fill::<pg_type::ScalarArrayOpExpr>(opt_abi(n), &mut out, 12, |s, o| {
            pack!(o, i32s = [i32::from(s.use_or()), s.location()], u32s = [s.opno(), s.opfuncid(), s.inputcollid()]);
            o.ptrs[0] = s.args().as_ptr().cast();
        }),
        38 => {
            out.tag = 13;
            if let Some((_, d)) = crate::pg::tagged(n).and_then(PgRef::operator) {
                pack!(out, u32s = [d.opno(), d.opfuncid(), d.inputcollid()]);
                out.ptrs[0] = d.args().as_ptr().cast();
            }
        }
        16 => fill::<pg_type::RelabelType>(opt_abi(n), &mut out, 14, |r, o| {
            o.i32s[0] = r.resulttypmod();
            pack!(o, u32s = [r.resulttype(), r.resultcollid()], ptrs = [r.arg().as_ptr()]);
        }),
        33 => fill::<pg_type::CoerceViaIO>(opt_abi(n), &mut out, 15, |c, o| {
            pack!(o, u32s = [c.resulttype(), c.resultcollid()], ptrs = [c.arg().as_ptr()]);
        }),
        21 => fill::<pg_type::PlaceHolderVar>(opt_abi(n), &mut out, 16, |p, o| {
            pack!(
                o,
                i32s = [p.phlevelsup() as i32, p.phid() as i32],
                ptrs = [p.phexpr().as_ptr(), p.phnullingrels().as_ptr().cast()]
            );
        }),
        15 => fill::<pg_type::SubLink>(opt_abi(n), &mut out, 17, |s, o| {
            pack!(
                o,
                i32s = [s.sub_link_type().0 as i32, s.location()],
                ptrs = [s.testexpr().as_ptr(), s.subselect().as_ptr()]
            );
        }),
        27 => fill::<pg_type::SubPlan>(opt_abi(n), &mut out, 18, |s, o| {
            pack!(
                o,
                i32s = [s.sub_link_type().0 as i32, i32::from(s.use_hash_table()), s.plan_id()],
                ptrs = [
                    s.testexpr().as_ptr(),
                    s.par_param().as_ptr().cast(),
                    s.args().as_ptr().cast(),
                    s.set_param().as_ptr().cast(),
                    s.param_ids().as_ptr().cast()
                ]
            );
        }),
        28 => out.tag = 19,
        17 => {
            let node = planner_node(&nu);
            out.tag = 20;
            out.u32s[0] = read::agg_fnoid(node) as u32;
            out.u32s[1] = read::agg_type(node) as u32;
            out.ptrs[0] = read::agg_args(node).cast();
            out.ptrs[1] = read::agg_filter(node).cast();
            out.ptrs[2] = read::agg_order(node).cast();
            out.ptrs[3] = read::agg_distinct(node).cast();
        }
        29 => out.tag = 21,
        19 => {
            let node = planner_node(&nu);
            out.tag = 22;
            out.i32s[0] = read::tle_resno(node) as i32;
            out.i32s[1] = read::tle_resjunk(node) as i32;
            out.ptrs[0] = read::tle_expr(node).cast();
        }
        42 => unsafe {
            let p = nu.cast();
            out.tag = 23;
            out.i32s[0] = i32::from(sift_pg_sys::pg_rinfo_pseudoconstant(p));
            out.i32s[1] = i32::from(sift_pg_sys::pg_rinfo_is_pushed_down(p));
            out.i32s[2] = i32::from(sift_pg_sys::pg_rinfo_is_clone(p));
            out.ptrs[0] = sift_pg_sys::pg_rinfo_clause(p).cast();
            out.ptrs[1] = sift_pg_sys::pg_rinfo_outer_relids(p).cast();
            out.ptrs[2] = sift_pg_sys::pg_rinfo_required_relids(p).cast();
        },
        1 => {
            let node = planner_node(&nu);
            let cmd = read::query_command_type(node);
            let jt = read::query_jointree(node);
            let rt = read::query_rtable(node);
            let tl = read::query_target_list(node);
            let hv = read::query_having_qual(node);
            let cte = read::query_cte_list(node);
            let pm = read::query_rteperminfos(node);
            let gc = read::query_group_clause(node);
            let fl = u32::from(read::query_has_aggs(node) != 0)
                | (u32::from(read::query_has_window_funcs(node) != 0) << 1)
                | (u32::from(read::query_has_target_srfs(node) != 0) << 2)
                | (u32::from(field!(&nu, Query, has_for_update)) << 3)
                | (u32::from(read::query_has_modifying_cte(node) != 0) << 4)
                | (u32::from(read::query_has_sub_links(node) != 0) << 5)
                | (u32::from(!gc.is_null()) << 6)
                | (u32::from(!read::query_grouping_sets(node).is_null()) << 7)
                | (u32::from(!hv.is_null()) << 8)
                | (u32::from(!read::query_limit_count(node).is_null()) << 9)
                | (u32::from(!read::query_limit_offset(node).is_null()) << 10)
                | (u32::from(!read::query_distinct_clause(node).is_null()) << 11)
                | (u32::from(!read::query_row_marks(node).is_null()) << 12)
                | (u32::from(!read::query_set_operations(node).is_null()) << 13)
                | (u32::from(!cte.is_null()) << 14);
            out.tag = 24;
            out.i32s[0] = cmd as i32;
            out.u32s[0] = fl;
            out.ptrs[0] = jt;
            out.ptrs[1] = rt.cast();
            out.ptrs[2] = tl.cast();
            out.ptrs[3] = hv.cast();
            out.ptrs[4] = cte.cast();
            out.ptrs[5] = pm.cast();
            out.ptrs[6] = gc.cast();
        }
        3 => {
            let node = planner_node(&nu);
            out.tag = 25;
            out.ptrs[0] = read::from_list(node).cast();
            out.ptrs[1] = read::from_quals(node);
        }
        4 => {
            let node = planner_node(&nu);
            out.tag = 26;
            out.i32s[0] = read::join_type(node) as i32;
            out.i32s[1] = read::join_index(node) as i32;
            out.ptrs[0] = read::join_left(node);
            out.ptrs[1] = read::join_right(node);
            out.ptrs[2] = read::join_quals(node);
        }
        23 => {
            let node = planner_node(&nu);
            out.tag = 27;
            out.i32s = [
                read::rte_kind(node) as i32,
                read::rte_relkind(node) as u8 as i32,
                read::rte_funcordinality(node) as i32,
                read::rte_security_barrier(node) as i32,
                read::rte_inh(node) as i32,
                read::rte_lateral(node) as i32,
                read::rte_in_from_cl(node) as i32,
                read::rte_perminfoindex(node) as i32,
            ];
            out.u32s[0] = read::rte_relid(node) as u32;
            out.u32s[1] = read::rte_jointype(node) as u32;
            out.ptrs[0] = read::rte_functions(node).cast();
            out.ptrs[1] = read::rte_subquery(node).cast();
            out.ptrs[2] = read::rte_tablesample(node);
            out.ptrs[3] = read::rte_security_quals(node).cast();
            out.ptrs[4] = read::rte_alias(node);
            out.ptrs[5] = read::rte_eref(node);
        }
        26 => fill::<pg_type::RangeTblFunction>(opt_abi(n), &mut out, 28, |f, o| {
            o.i32s[0] = f.funccolcount();
            pack!(
                o,
                ptrs = [
                    f.funcexpr().as_ptr(),
                    f.funccolnames().as_ptr().cast(),
                    f.funccoltypes().as_ptr().cast(),
                    f.funccoltypmods().as_ptr().cast()
                ]
            );
        }),
        2 => {
            out.tag = 29;
            out.i32s[0] = read::range_index(planner_node(&nu)) as i32;
        }
        20 => {
            out.tag = 30;
            out.i32s[0] = list_length(n.as_ptr().cast()) as i32;
        }
        43 => {
            out.tag = 31;
            out.cstr =
                inspect::string_value(planner_node(&n.as_ptr().cast())).as_ptr().cast::<sift_abi::PgNode>().cast();
        }
        18 => {
            out.tag = 32;
            out.ptrs[0] = child!(&nu, CoalesceExpr, args).as_ptr().cast();
        }
        44 => out.tag = 33,
        40 => fill::<pg_type::RowCompareExpr>(opt_abi(n), &mut out, 34, |r, o| {
            pack!(o, ptrs = [r.largs().as_ptr(), r.rargs().as_ptr()]);
        }),
        45 => {
            let json = required_node::<pg_type::JsonExpr>(&nu)?;
            let fe = json.formatted_expr().as_ptr();
            let ps = json.path_spec().as_ptr();
            let pv = json.passing_values().as_ptr().cast();
            let (oe, oer) =
                unsafe { (PgRef::from_raw(json.on_empty().cast()), PgRef::from_raw(json.on_error().cast())) };
            out.tag = 35;
            pack!(out, ptrs = [fe, ps, pv]);
            out.ptrs[3] = crate::plan::fields::json_behavior_expr(oe).as_ptr().cast();
            out.ptrs[4] = crate::plan::fields::json_behavior_expr(oer).as_ptr().cast();
        }
        46 => {
            out.tag = 36;
            out.ptrs[0] = child!(&nu, ArrayExpr, elements).as_ptr().cast();
        }
        37 => out.tag = 37,
        47 => {
            let n_special_join_info = planner_node::<pg_type::SpecialJoinInfo>(&nu);
            let jt = n_special_join_info.map(|v| v.jointype().0).unwrap_or_default() as u64;
            let mr = n_special_join_info.and_then(|v| Child::node_opt(v.min_righthand())).as_ptr();
            out.tag = 38;
            out.i32s[0] = jt as i32;
            out.ptrs[0] = mr.cast();
        }
        25 => {
            out.tag = 39;
            out.ptrs[0] = child!(&nu, CommonTableExpr, ctequery).as_ptr().cast();
        }
        48 => {
            out.tag = 40;
            if let Some(node) = crate::pg::tagged(n) {
                out.i32s[0] = crate::plan::fields::param_id(node);
            }
        }
        49 => {
            let n_nest_loop_param = planner_node::<pg_type::NestLoopParam>(&nu);
            let no = n_nest_loop_param.map(|v| v.paramno()).unwrap_or_default() as u64;
            let val = n_nest_loop_param.and_then(|v| Child::node_opt(v.paramval())).as_ptr();
            out.tag = 41;
            out.i32s[0] = no as i32;
            out.ptrs[0] = val.cast();
        }
        _ => inspect_plan_or_state(opt_abi(n), 0, plan_tag, &mut out),
    }
    Ok(out)
}
