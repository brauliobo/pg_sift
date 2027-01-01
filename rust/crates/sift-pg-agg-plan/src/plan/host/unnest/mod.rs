#[cfg(feature = "host-pg")]
pub mod ops;
#[cfg(feature = "host-pg")]
pub mod plan_exec;
pub use crate::pg::p2u;
use crate::pg::{opt_abi, planner_node, planner_operator, required_node};
use crate::plan::fields::{Child, child, field};

use crate::plan::host::client::{fd_batch, fd_get, field_pointer, list_length, list_node, node_tags, read};
use crate::plan::host::fields::*;
use crate::plan::host::inspect;
pub use crate::plan::host::join::u2p;
use crate::plan::unnest::host::SiftUnPgNode;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_sys::pg as pg_type;
fn inspect_plan_or_state(n: crate::pg::NodeOpt<'_>, hint: u32, plan_tag: u8, out: &mut SiftUnPgNode) {
    let field_ptr = |id| field_pointer(n.as_ptr(), id);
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
            2 => field_ptr(FD_INDEXSCAN_INDEXQUALORIG),
            3 => {
                let n_index_only_scan = crate::plan::fields::typed::<pg_type::IndexOnlyScan>(n);
                let rc = n_index_only_scan.and_then(|v| Child::node_opt(v.recheckqual())).as_ptr() as u64;
                let iq = n_index_only_scan.and_then(|v| Child::node_opt(v.indexqual())).as_ptr() as u64;
                u2p(if rc != 0 { rc } else { iq })
            }
            4 => field_ptr(FD_BITMAPHEAPSCAN_BITMAPQUALORIG),
            5 => field_ptr(FD_NL_NESTPARAMS),
            6 => field_ptr(FD_LIMIT_LIMITCOUNT),
            7 => field_ptr(FD_RESULT_RESCONSTANTQUAL),
            _ => ptr::null_mut(),
        };
        let p3 = match plan_sk {
            3 => field_ptr(FD_INDEXONLYSCAN_INDEXTLIST),
            5 => field_ptr(FD_JOIN_JOINQUAL),
            6 => field_ptr(FD_LIMIT_LIMITOFFSET),
            _ => ptr::null_mut(),
        };
        out.tag = 42;
        out.f64 = f64::from_bits(cost);
        pack!(out, i32s = [plan_sk, a1]);
        pack!(out, ptrs = [tl, ql, p2, p3]);
    } else if hint == 2 || state_sk != 0 {
        let n_plan_state = crate::plan::fields::typed::<pg_type::PlanState>(n);
        let pl = n_plan_state.and_then(|v| Child::node_opt(v.plan())).as_ptr();
        let lt = n_plan_state.and_then(|v| Child::node_opt(v.lefttree())).as_ptr();
        let rt = n_plan_state.and_then(|v| Child::node_opt(v.righttree())).as_ptr();
        let p3 = match state_sk {
            1 => field_ptr(FD_SUBQUERYSCANSTATE_SUBPLAN),
            2 => {
                let cps = field_ptr(FD_CUSTOMSCANSTATE_CUSTOM_PS);
                if !cps.is_null() { list_node(cps.cast(), 0).cast() } else { ptr::null_mut() }
            }
            _ => ptr::null_mut(),
        };
        let p4 = match state_sk {
            3 | 4 | 6 => field_ptr(FD_SCANSTATE_SS_CURRENTRELATION),
            _ => ptr::null_mut(),
        };
        let p5 = if (3..=5).contains(&state_sk) {
            field_ptr(
                [
                    FD_INDEXSCANSTATE_ISS_RELATIONDESC,
                    FD_INDEXONLYSCANSTATE_IOSS_RELATIONDESC,
                    FD_BITMAPINDEXSCANSTATE_BISS_RELATIONDESC,
                ][(state_sk - 3) as usize],
            )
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
        8 => decode(opt_abi(n), &mut out, 3, PARAM_NODE),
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
        30 => decode(opt_abi(n), &mut out, 9, CASEEXPR_NODE),
        31 => {
            decode(opt_abi(n), &mut out, 10, [Ptr(FD_CASEWHEN_EXPR), Ptr(FD_CASEWHEN_RESULT)]);
        }
        32 => out.tag = 11,
        14 => decode(opt_abi(n), &mut out, 12, SCALARARRAYOPEXPR_NODE),
        38 => decode(opt_abi(n), &mut out, 13, DISTINCTEXPR_NODE),
        16 => decode(opt_abi(n), &mut out, 14, RELABELTYPE_NODE),
        33 => decode(opt_abi(n), &mut out, 15, COERCEVIAIO_NODE),
        21 => decode(opt_abi(n), &mut out, 16, PLACEHOLDERVAR_NODE),
        15 => {
            let node = planner_node(&nu);
            out.tag = 17;
            out.i32s[0] = read::sublink_type(node) as i32;
            out.i32s[1] = read::sublink_location(node) as i32;
            out.ptrs[0] = read::sublink_test(node);
            out.ptrs[1] = read::sublink_select(node);
        }
        27 => decode(opt_abi(n), &mut out, 18, SUBPLAN_NODE),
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
        26 => decode(opt_abi(n), &mut out, 28, RANGETBLFUNCTION_NODE),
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
        40 => {
            decode(opt_abi(n), &mut out, 34, [Ptr(FD_ROWCOMPAREEXPR_LARGS), Ptr(FD_ROWCOMPAREEXPR_RARGS)]);
        }
        45 => {
            let json = required_node::<pg_type::JsonExpr>(&nu)?;
            let fe = json.formatted_expr().as_ptr();
            let ps = json.path_spec().as_ptr();
            let pv = json.passing_values().as_ptr().cast();
            let oe = json.on_empty();
            let oer = json.on_error();
            out.tag = 35;
            pack!(out, ptrs = [fe, ps, pv]);
            out.ptrs[3] = if !oe.is_null() {
                field_pointer(oe.cast_const().cast(), FD_JSONBEHAVIOR_EXPR)
            } else {
                ptr::null_mut()
            };
            out.ptrs[4] = if !oer.is_null() {
                field_pointer(oer.cast_const().cast(), FD_JSONBEHAVIOR_EXPR)
            } else {
                ptr::null_mut()
            };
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
            out.i32s[0] = fd_get(n.as_ptr().cast_const(), FD_PLANNERPARAMITEM_PARAMID) as i32;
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
enum NodeField {
    Int(u16),
    Oid(u16),
    Ptr(u16),
}
fn decode<const N: usize>(n: crate::pg::NodeOpt<'_>, out: &mut SiftUnPgNode, tag: u16, fields: [NodeField; N]) {
    const {
        assert!(N <= 8);
    }
    let ids = fields.each_ref().map(|field| match field {
        Int(id) | Oid(id) | Ptr(id) => *id,
    });
    out.tag = tag;
    let mut ints = out.i32s.iter_mut();
    let mut oids = out.u32s.iter_mut();
    let mut pointers = out.ptrs.iter_mut();
    for (field, value) in fields.into_iter().zip(fd_batch(n.as_ptr().cast_const(), ids)) {
        match field {
            Int(_) => {
                if let Some(slot) = ints.next() {
                    *slot = value as i32;
                }
            }
            Oid(_) => {
                if let Some(slot) = oids.next() {
                    *slot = value as u32;
                }
            }
            Ptr(_) => {
                if let Some(slot) = pointers.next() {
                    *slot = u2p(value).cast();
                }
            }
        }
    }
}
use NodeField::*;
const PARAM_NODE: [NodeField; 5] = [
    Int(FD_PARAM_PARAMKIND),
    Int(FD_PARAM_PARAMID),
    Int(FD_PARAM_PARAMTYPMOD),
    Oid(FD_PARAM_PARAMTYPE),
    Oid(FD_PARAM_PARAMCOLLID),
];
const CASEEXPR_NODE: [NodeField; 6] = [
    Int(FD_CASEEXPR_LOCATION),
    Oid(FD_CASEEXPR_CASETYPE),
    Oid(FD_CASEEXPR_CASECOLLID),
    Ptr(FD_CASEEXPR_ARG),
    Ptr(FD_CASEEXPR_ARGS),
    Ptr(FD_CASEEXPR_DEFRESULT),
];
const SCALARARRAYOPEXPR_NODE: [NodeField; 6] = [
    Int(FD_SCALARARRAYOPEXPR_USEOR),
    Int(FD_SCALARARRAYOPEXPR_LOCATION),
    Oid(FD_SCALARARRAYOPEXPR_OPNO),
    Oid(FD_SCALARARRAYOPEXPR_OPFUNCID),
    Oid(FD_SCALARARRAYOPEXPR_INPUTCOLLID),
    Ptr(FD_SCALARARRAYOPEXPR_ARGS),
];
const DISTINCTEXPR_NODE: [NodeField; 4] = [
    Oid(FD_DISTINCTEXPR_OPNO),
    Oid(FD_DISTINCTEXPR_OPFUNCID),
    Oid(FD_DISTINCTEXPR_INPUTCOLLID),
    Ptr(FD_DISTINCTEXPR_ARGS),
];
const RELABELTYPE_NODE: [NodeField; 4] = [
    Int(FD_RELABELTYPE_RESULTTYPMOD),
    Oid(FD_RELABELTYPE_RESULTTYPE),
    Oid(FD_RELABELTYPE_RESULTCOLLID),
    Ptr(FD_RELABELTYPE_ARG),
];
const COERCEVIAIO_NODE: [NodeField; 3] =
    [Oid(FD_COERCEVIAIO_RESULTTYPE), Oid(FD_COERCEVIAIO_RESULTCOLLID), Ptr(FD_COERCEVIAIO_ARG)];
const PLACEHOLDERVAR_NODE: [NodeField; 4] = [
    Int(FD_PLACEHOLDERVAR_PHLEVELSUP),
    Int(FD_PLACEHOLDERVAR_PHID),
    Ptr(FD_PLACEHOLDERVAR_PHEXPR),
    Ptr(FD_PLACEHOLDERVAR_PHNULLINGRELS),
];
const SUBPLAN_NODE: [NodeField; 8] = [
    Int(FD_SUBPLAN_SUBLINKTYPE),
    Int(FD_SUBPLAN_USEHASHTABLE),
    Int(FD_SUBPLAN_PLAN_ID),
    Ptr(FD_SUBPLAN_TESTEXPR),
    Ptr(FD_SUBPLAN_PARPARAM),
    Ptr(FD_SUBPLAN_ARGS),
    Ptr(FD_SUBPLAN_SETPARAM),
    Ptr(FD_SUBPLAN_PARAMIDS),
];
const RANGETBLFUNCTION_NODE: [NodeField; 5] = [
    Int(FD_RANGETBLFUNCTION_FUNCCOLCOUNT),
    Ptr(FD_RANGETBLFUNCTION_FUNCEXPR),
    Ptr(FD_RANGETBLFUNCTION_FUNCCOLNAMES),
    Ptr(FD_RANGETBLFUNCTION_FUNCCOLTYPES),
    Ptr(FD_RANGETBLFUNCTION_FUNCCOLTYPMODS),
];
