#![cfg(feature = "host-pg")]
use crate::plan::host::client::fd_ptr;
mod plan_fields;
use super::*;
use crate::ile::safety;
use crate::pg::NodeOpt;
use crate::plan::bridge::ir::pg_ptr;

use crate::plan::host::inlines::host_op;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{inspect, pg};
use crate::plan::join::pg::{p_u64, u64_p};
use crate::plan::node::datum;
use crate::plan::scope::pg_leaf;
use core::ffi::c_void;
pub use plan_fields::*;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::PgRefOpt;

pub fn type_class(a: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];

    out[0] = checks::type_class(a)?;
    Ok(out)
}
pub fn rel_security_ok(a: Root<'_>, b: Option<PgRef<'_, pg_type::RelOptInfo>>) -> Result<u64, SiftError> {
    let a = a.as_ptr().cast::<PgNode>();
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();
    let pb = b.as_ptr().cast::<PgNode>();
    host_op!(ap, scope_catalog, u = [6, u64_p(a), 37], i = [6], p = [a, pb])?;
    Ok(ap.action)
}
pub fn fix_ops(a: u64) -> Result<(), SiftError> {
    let pa = p_u64::<c_void>(a);

    pg::ast_fix_ops(pa.cast())?;
    Ok(())
}
fn scope_cat_u6(a: u64, sub: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();
    let pa = p_u64::<c_void>(a);
    host_op!(ap, scope_catalog, u = [6, a, sub], i = [6], p = [pa.cast(), core::ptr::null_mut::<PgNode>()])?;
    Ok(ap.action)
}
pub fn varnos(a: Root<'_>, b: u64) -> Result<u64, SiftError> {
    let a = a.as_ptr().cast::<PgNode>();
    let pb = p_u64::<c_void>(b);
    Ok(u64_p(pg::ast_varnos(pb.cast(), a)?))
}
pub fn query_reads_rls(a: Query<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::query_reads_rls_impl(a)?))
}
pub fn planned_query_may_raise(a: Root<'_>) -> Result<u64, SiftError> {
    let a = a.as_ptr().cast::<PgNode>();
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();
    let pb = core::ptr::null_mut();
    host_op!(ap, scope_catalog, u = [6, u64_p(a), 41], i = [6], p = [a, pb])?;
    Ok(ap.action)
}
pub fn planned_rinfos_may_raise(
    a: NodeOpt<'_>,
    b: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::Node>,
) -> Result<u64, SiftError> {
    Ok(u64::from(safety::planned_clauses_raise(crate::pg::required_node(&a.as_ptr().cast())?, b)?))
}
pub fn rel_has_placeholder(a: Root<'_>, b: u64) -> Result<u64, SiftError> {
    let a = a.as_ptr().cast::<PgNode>();
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();
    let pb = p_u64::<c_void>(b);
    host_op!(ap, scope_catalog, u = [6, b, 54], i = [6], p = [a, pb.cast()])?;
    Ok(ap.action)
}
pub fn operator_info(a: u64) -> Result<u64, SiftError> {
    let ap = pg::operator_info(a)?;

    Ok(ap.function)
}
pub fn default_operator_strategy(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(i64::from(safety::op_strategy_impl(a as u32, b as u32)?) as u64)
}
pub fn implied(a: u64, b: u64) -> Result<u64, SiftError> {
    let pa = p_u64::<c_void>(a);
    let pb = p_u64::<c_void>(b);
    pg::ast_implied(pa.cast(), pb.cast(), 0)
}
pub fn ands_explicit(a: u64) -> Result<*mut PgNode, SiftError> {
    let pa = p_u64::<c_void>(a);

    pg::ast_ands_explicit(pa.cast())
}
pub fn agg(a: NodeOpt<'_>) -> Result<u64, SiftError> {
    let pa = a.as_ptr();

    let ca = pg::ast_agg(pa)?;
    if ca != 0 { Ok(1) } else { pg::ast_window(pa) }
}
pub fn planned_raises(a: Root<'_>, b: Option<PgRef<'_, pg_type::Node>>) -> Result<u64, SiftError> {
    if a.is_some() {
        checks::planned_raises(crate::pg::opt_abi(a), crate::pg::opt_abi(b))
    } else {
        checks::may_raise(crate::pg::opt_abi(b))
    }
}
pub fn operator_strict(a: u64) -> Result<u64, SiftError> {
    let ap = pg::operator_info(a)?;

    Ok(ap.strict)
}
pub fn refuted(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    let pb = b;
    pg::ast_refuted(a, pb, 0)
}
pub fn operator_commutator(a: u64) -> Result<u64, SiftError> {
    let ap = pg::operator_info(a)?;

    Ok(ap.commutator)
}
pub(crate) use checks::{plain_var, query_raises};
pub(crate) use pg::{
    ast_has_vars as has_vars, ast_mutable as mutable, ast_strip_coercions as strip_coercions, ast_subplans as subplans,
    ast_volatile as volatile, pathkeys_contained,
};
pub fn parallel_safe(a: NodeOpt<'_>, b: u64) -> Result<u64, SiftError> {
    let pb = p_u64::<c_void>(b);
    pg::parallel_safe(a.as_ptr(), pb.cast())
}
pub fn type_len(a: u64) -> Result<u64, SiftError> {
    let ap = pg::type_len(a as u32)?;
    Ok(ap as u64)
}
pub fn type_native(a: u64) -> Result<u64, SiftError> {
    Ok(u64::from(datum::type_native(a as u32)?))
}
pub fn scope_expr(a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let pa = p_u64::<c_void>(a);
    let pb = p_u64::<c_void>(b);
    let value: Result<u64, SiftError> = match c {
        0 => {
            let ap = pg::expression_info(pa.cast())?;
            out[1] = ap.typmod as u64;
            out[2] = ap.collation;
            Ok(ap.ty)
        }
        1 => Ok(pg::ast_equal(pa.cast(), pb.cast())?),
        2 => Ok(u64_p(pg::ast_copy(pa.cast())?)),
        3 => {
            if a == 0 {
                Ok(0)
            } else if node_tags(pa.cast_const().cast(), false).1 == 20 {
                Ok(a)
            } else {
                Ok(u64_p(pg::ast_ands_implicit(pa.cast())?))
            }
        }
        4 => Ok(u64_p(pg::ast_ands_explicit(pa.cast())?)),
        5 => Ok(u64_p(pg::ast_varnos(pb.cast(), pa.cast())?)),
        6 => Ok(pg::ast_has_vars(pa.cast())?),
        7 => Ok(pg::ast_volatile(pa.cast())?),
        8 => Ok(pg::ast_subplans(pa.cast())?),
        9 => Ok(pg::ast_vars_at_level(pa.cast(), 1)?),
        10 => Ok(pg::ast_returns_set(pa.cast())?),
        11 => Ok(pg::ast_is_and(pa.cast())),
        12 => Ok(pg::ast_is_or(pa.cast())),
        15 => {
            if a != 0 {
                checks::planned_raises(pg_ptr(a), pg_ptr(b))
            } else {
                checks::may_raise(pg_ptr(b))
            }
        }
        16 => node_quiet(a),
        44 => node_alone(a),
        17 => checks::has_param(pg_ptr(a)),
        19 | 20 | 36 => {
            let ap = pg::operator_info(a)?;
            Ok(if c == 19 {
                ap.function
            } else if c == 20 {
                ap.commutator
            } else {
                ap.strict
            })
        }
        21 => match b {
            0 => pg::type_element(a as u32),
            1 => pg::type_is_array(a as u32),
            _ => pg::type_array(a as u32),
        },
        22 => Ok(pg::type_collatable(a as u32)? | (pg::type_byval(a as u32)? << 1)),
        23 => pg::operator_strategy(a, b),
        24 => pg::btree_family(a as u32),
        25 => pg::family_proc(a, b, b, 1),
        26 => checks::plain_var(crate::pg::node_ptr(a)),
        27 => default_operator_strategy(a, b),
        28 => {
            let ap = pg::function_info(a)?;
            Ok(ap.volatility & 0xFF)
        }
        29 => pg::deterministic(a as u32),
        30 => {
            let ca = pg::ast_agg(pa.cast())?;
            if ca != 0 { Ok(1) } else { pg::ast_window(pa.cast()) }
        }
        34 => {
            pg::ast_check_stack()?;
            Ok(0)
        }
        _ => {
            let mut ap = crate::plan::host::operations::ApScopeCatalog::default();
            host_op!(
                ap,
                scope_catalog,
                u = [6, if c == 54 { b } else { a }, c as u64],
                i = [6],
                p = [pa.cast::<PgNode>(), pb.cast::<PgNode>()]
            )?;
            Ok(ap.action)
        }
    };
    out[0] = value?;
    Ok(out)
}
pub fn coerce_via_io_fields(a: u64) -> Result<(u64, u64, u64), SiftError> {
    let n = p_u64::<PgNode>(a);
    let node = planner_node::<pg_type::CoerceViaIO>(&n);
    let arg = node.and_then(|v| v.arg()).map_or(0, |item| u64_p(item.as_ptr()));
    let rt = node.map_or(0, |v| v.resulttype() as u64);
    let rc = node.map_or(0, |v| v.resultcollid() as u64);
    Ok((arg, rt, rc))
}
pub fn func_expr_fields(a: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = p_u64::<PgNode>(a);
    Ok(planner_node::<pg_type::FuncExpr>(&n).map_or((0, 0, 0, 0), |v| {
        (
            u64_p(v.args().as_ptr()),
            v.funcid().into(),
            v.funcresulttype().into(),
            u64::from(v.funccollid()) | (u64::from(v.inputcollid()) << 32),
        )
    }))
}
pub fn aggref_args_fields(a: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = a.as_ptr();
    let node = planner_node::<pg_type::Aggref>(&n);
    let args = node.map_or(0, |v| u64_p(v.args().as_ptr()));
    let flt = node.and_then(|v| v.aggfilter()).map_or(0, |item| u64_p(item.as_ptr()));
    let ty = node.map_or(0, |v| v.aggtype() as u64);
    let ic = node.map_or(0, |v| v.inputcollid() as u64);
    let distinct = node.is_some_and(|v| !v.aggdistinct().is_empty());
    let ordered = node.is_some_and(|v| !v.aggorder().is_empty());
    let st = u64::from(node.is_some_and(|v| v.aggstar()));
    Ok((args, flt, ty | (ic << 32), u64::from(distinct) | (u64::from(ordered) << 1) | (u64::from(st != 0) << 2)))
}
pub fn rangetblref_rtindex(a: u64) -> Result<u64, SiftError> {
    let n = p_u64::<PgNode>(a);
    Ok(planner_node::<pg_type::RangeTblRef>(&n).map_or(0, |v| v.rtindex() as u64))
}
pub fn appendrelinfo_parent_relid_fields(a: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let n = a.as_ptr();
    let node = planner_node::<pg_type::AppendRelInfo>(&n);
    let pr = node.map_or(0, |v| v.parent_relid() as u64);
    let cr = node.map_or(0, |v| v.child_relid() as u64);
    Ok((pr, cr))
}
pub fn commontableexpr_ctename_fields(a: u64) -> Result<(u64, u64, u64), SiftError> {
    let n = p_u64::<PgNode>(a);
    let node = planner_node::<pg_type::CommonTableExpr>(&n);
    let nm = node.and_then(|v| v.ctename()).map_or(0, |item| u64_p(item.as_ptr()));
    let rc = u64::from(node.is_some_and(|v| v.cterecursive()));
    let q = node.and_then(|v| v.ctequery()).map_or(0, |item| u64_p(item.as_ptr()));
    Ok((nm, u64::from(rc != 0), q))
}
pub fn restrict_info_fields(a: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = p_u64::<PgNode>(a);
    let node = planner_node::<pg_type::RestrictInfo>(&n);
    let cl = node.and_then(|v| v.clause()).map_or(0, |item| u64_p(item.as_ptr()));
    let pc = u64::from(node.is_some_and(|v| v.pseudoconstant()));
    let rr = node.map_or(0, |v| u64_p(v.required_relids().as_ptr()));
    let sl = node.map_or(0, |v| v.security_level() as u64);
    Ok((cl, u64::from(pc != 0), rr, sl))
}
pub fn string_value(a: u64) -> Result<*mut PgNode, SiftError> {
    let n = p_u64::<PgNode>(a);
    Ok(inspect::string_value(n.cast()))
}
pub fn op_expr_fields(a: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = p_u64::<PgNode>(a);
    Ok(crate::pg::planner_operator(&n).map_or((0, 0, 0, 0), |v| {
        (
            u64_p(v.args().as_ptr()),
            v.opno().into(),
            v.opfuncid().into(),
            u64::from(v.opcollid()) | (u64::from(v.inputcollid()) << 32),
        )
    }))
}
pub fn boolexpr_args_fields(a: u64) -> Result<(u64, u64), SiftError> {
    let n = p_u64::<PgNode>(a);
    let node = planner_node::<pg_type::BoolExpr>(&n);
    let args = node.map_or(0, |v| u64_p(v.args().as_ptr()));
    let bop = node.map_or(0, |v| v.boolop().0 as u64);
    Ok((
        args,
        if bop == 0 {
            0
        } else if bop == 1 {
            1
        } else {
            2
        },
    ))
}
pub fn nulltest_arg_fields(a: u64) -> Result<(u64, u64, u64), SiftError> {
    let n = p_u64::<PgNode>(a);
    let node = planner_node::<pg_type::NullTest>(&n);
    let arg = node.and_then(|v| v.arg()).map_or(0, |item| u64_p(item.as_ptr()));
    let nt = node.map_or(0, |v| v.nulltesttype().0 as u64);
    let ir = u64::from(node.is_some_and(|v| v.argisrow()));
    Ok((arg, u64::from(nt != 0), u64::from(ir != 0)))
}
pub fn target_entry_fields(a: u64) -> Result<(u64, u64), SiftError> {
    let n = p_u64::<PgNode>(a);
    let node = planner_node::<pg_type::TargetEntry>(&n);
    let ex = node.and_then(|v| v.expr()).map_or(0, |item| u64_p(item.as_ptr()));
    let rj = u64::from(node.is_some_and(|v| v.resjunk()));
    Ok((ex, u64::from(rj != 0)))
}
pub fn casetestexpr_collation(a: NodeOpt<'_>) -> Result<u64, SiftError> {
    let n = a.as_ptr();
    Ok(planner_node::<pg_type::CaseTestExpr>(&n).map_or(0, |v| v.collation() as u64))
}
pub fn scalar_array_op_fields(a: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = p_u64::<PgNode>(a);
    let node = planner_node::<pg_type::ScalarArrayOpExpr>(&n);
    let args = node.map_or(0, |v| u64_p(v.args().as_ptr()));
    let on = node.map_or(0, |v| v.opno() as u64);
    let uo = u64::from(node.is_some_and(|v| v.use_or()));
    let ic = node.map_or(0, |v| v.inputcollid() as u64);
    Ok((args, on, u64::from(uo != 0), ic))
}
pub fn minmaxexpr_minmaxcollid_fields(a: Option<PgRef<'_, pg_type::MinMaxExpr>>) -> Result<u64, SiftError> {
    let mc = a.map_or(0, |v| v.minmaxcollid() as u64);
    let ic = a.map_or(0, |v| v.inputcollid() as u64);
    Ok(mc | (ic << 32))
}
pub fn rowcompareexpr_inputcollids(a: Option<PgRef<'_, pg_type::RowCompareExpr>>) -> Result<u64, SiftError> {
    Ok(a.map_or(0, |v| u64_p(v.inputcollids().as_ptr())))
}
pub fn from_list(a: u64) -> u64 {
    planner_node::<pg_type::FromExpr>(&p_u64(a)).map_or(0, |v| u64_p(v.fromlist().as_ptr()))
}
pub fn joinexpr_jointype_fields(a: u64) -> (u64, u64, u64, u64) {
    let n = p_u64::<PgNode>(a);
    let node = planner_node::<pg_type::JoinExpr>(&n);
    let jt = node.map_or(0, |v| v.jointype().0 as u64);
    let al = node.and_then(|v| v.alias()).map_or(0, |item| u64_p(item.as_ptr()));
    let rti = node.map_or(0, |v| v.rtindex() as u64);
    let l = node.and_then(|v| v.larg()).map_or(0, |item| u64_p(item.as_ptr()));
    let r = node.and_then(|v| v.rarg()).map_or(0, |item| u64_p(item.as_ptr()));
    let q = node.and_then(|v| v.quals()).as_ptr().cast::<sift_abi::PgNode>();
    let jc = match jt {
        0 => 0,
        1 => 1,
        4 => 4,
        5 => 5,
        _ => 99,
    };
    (jc | (u64::from(al != 0) << 8) | ((rti & 0xFFFF_FFFF) << 16), l, r, u64_p(q))
}
pub fn descending(a: u64) -> Result<(u64, u64, u64), SiftError> {
    let n = p_u64::<PgNode>(a);
    let node = planner_node::<pg_type::PathKey>(&n);
    let ec = node.and_then(|v| v.pk_eclass()).map_or(0, |item| u64_p(item.as_ptr()));
    let opf = node.map_or(0, |v| v.pk_opfamily() as u64);
    let nf = u64::from(node.is_some_and(|v| v.pk_nulls_first()));
    let desc = inspect::descending(n.cast());
    Ok((ec, opf, u64::from(nf != 0) | (u64::from(desc != 0) << 1)))
}
pub fn param_paramkind_fields(a: Option<PgRef<'_, pg_type::Param>>) -> Result<u64, SiftError> {
    let pk = a.map_or(0, |v| v.paramkind().0 as u64);
    Ok(if pk <= 2 { pk } else { 99 })
}
pub fn sortgroupclause_sortop_fields(a: u64) -> Result<(u64, u64), SiftError> {
    let n = p_u64::<PgNode>(a);
    let node = planner_node::<pg_type::SortGroupClause>(&n);
    let so = node.map_or(0, |v| v.sortop() as u64);
    let nf = u64::from(node.is_some_and(|v| v.nulls_first()));
    Ok((so, u64::from(nf != 0)))
}
pub fn integer_value(a: u64) -> Result<u64, SiftError> {
    let n = p_u64::<PgNode>(a);
    Ok(inspect::integer_value(n.cast()))
}
pub fn boolean_value(a: u64) -> Result<u64, SiftError> {
    let n = p_u64::<PgNode>(a);
    Ok(inspect::boolean_value(n.cast()))
}
pub fn scope_node(n: NodeOpt<'_>, kind: i32) -> Result<[u64; 4], SiftError> {
    use crate::plan::pb::typed;
    use pg_type::*;
    let a = u64_p(n.as_ptr());
    Ok(match kind {
        1 => op_expr_fields(a)?.into(),
        2 => func_expr_fields(a)?.into(),
        3 => typed::<CoerceViaIO>(n).map_or([0, 0, 1, 0], |v| {
            let format = match v.coerceformat().0 {
                0 => 1,
                2 => 2,
                1 => 3,
                _ => 0,
            };
            [u64_p(v.arg().as_ptr()), v.resulttype().into(), format, v.resultcollid().into()]
        }),
        4 => typed::<CaseExpr>(n).map_or([0; 4], |v| {
            [
                u64_p(v.arg().as_ptr()),
                u64_p(v.args().as_ptr()),
                u64_p(v.defresult().as_ptr()),
                u64::from(v.casetype()) | (u64::from(v.casecollid()) << 32),
            ]
        }),
        5 => typed::<CaseWhen>(n).map_or([0; 4], |v| [u64_p(v.expr().as_ptr()), u64_p(v.result().as_ptr()), 0, 0]),
        6 => typed::<BoolExpr>(n).map_or([0; 4], |v| [u64_p(v.args().as_ptr()), (v.boolop().0 as u64).min(2), 0, 0]),
        7 => typed::<NullTest>(n)
            .map_or([0; 4], |v| [u64_p(v.arg().as_ptr()), v.nulltesttype().0 as u64, v.argisrow().into(), 0]),
        8 => typed::<BooleanTest>(n).map_or([0; 4], |v| [u64_p(v.arg().as_ptr()), 0, 0, 0]),
        9 => typed::<CoalesceExpr>(n).map_or([0; 4], |v| [u64_p(v.args().as_ptr()), 0, 0, 0]),
        10 => typed::<RelabelType>(n).map_or([0; 4], |v| [u64_p(v.arg().as_ptr()), 0, 0, 0]),
        11 => typed::<TargetEntry>(n).map_or([0; 4], |v| {
            [u64_p(v.expr().as_ptr()), v.resno() as u16 as u64, v.resjunk().into(), v.ressortgroupref().into()]
        }),
        12 => restrict_info_fields(a)?.into(),
        13 => typed::<FromExpr>(n).map_or([0; 4], |v| [u64_p(v.fromlist().as_ptr()), u64_p(v.quals().as_ptr()), 0, 0]),
        14 => [rangetblref_rtindex(a)?, 0, 0, 0],
        15 => scalar_array_op_fields(a)?.into(),
        16 => typed::<SubLink>(n).map_or([0; 4], |v| {
            let query = v.subselect().and_then(PgRef::cast::<pg_type::Query>);
            [v.sub_link_type().0 as u64, u64_p(query.as_ptr()), u64_p(v.testexpr().as_ptr()), query.is_some().into()]
        }),
        17 => {
            let (args, filter, types, flags) = aggref_args_fields(n)?;
            [args, filter, types, flags]
        }
        19 => joinexpr_jointype_fields(a).into(),
        20 => typed::<Param>(n).map_or([0; 4], |v| {
            let kind = v.paramkind().0 as u64;
            [if kind <= 2 { kind } else { 99 }, v.paramid() as u32 as u64, v.paramtype().into(), 0]
        }),
        21 => {
            let (kind, left, right) = specialjoininfo_jointype_fields(u64_p(n.as_ptr()))?;
            [kind, left, right, planner_node::<pg_type::SpecialJoinInfo>(&n.as_ptr()).map_or(0, |v| v.ojrelid() as u64)]
        }
        _ => typed::<ArrayExpr>(n).map_or([0; 4], |v| [u64_p(v.elements().as_ptr()), 0, 0, 0]),
    })
}
pub fn pathtarget_exprs(a: u64) -> Result<u64, SiftError> {
    let n = p_u64::<PgNode>(a);
    Ok(planner_node::<pg_type::PathTarget>(&n).map_or(0, |v| u64_p(v.exprs().as_ptr())))
}
fn expression_operation(node: Root<'_>, other: u64, operation: u64) -> Result<u64, SiftError> {
    let node = node.as_ptr().cast::<PgNode>();
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();
    host_op!(ap, scope_catalog, u = [6, u64_p(node), operation], i = [6], p = [node, p_u64::<PgNode>(other).cast()])?;
    Ok(ap.action)
}
pub fn collation_deterministic(a: u64) -> Result<u64, SiftError> {
    scope_cat_u6(a, 13)
}
pub fn node_quiet(a: u64) -> Result<u64, SiftError> {
    Ok(u64::from(safety::node_quiet_impl(planner_node(&p_u64::<PgNode>(a)))?))
}
pub fn operator_strategy(a: u64, b: u64) -> Result<u64, SiftError> {
    pg::operator_strategy(a, b)
}
pub fn node_alone(a: u64) -> Result<u64, SiftError> {
    Ok(u64::from(safety::node_alone_impl(planner_node(&p_u64::<PgNode>(a)))?))
}
pub fn deterministic(a: u64) -> Result<u64, SiftError> {
    pg::deterministic(a as u32)
}
pub fn type_collatable(a: u64) -> Result<u64, SiftError> {
    Ok(pg::type_collatable(a as u32)? | (pg::type_byval(a as u32)? << 1))
}
pub fn keymap_type(a: u64) -> Result<u64, SiftError> {
    scope_cat_u6(a, 32)
}
pub fn guc_independent_type(a: u64) -> Result<u64, SiftError> {
    scope_cat_u6(a, 31)
}
pub fn type_element(a: u64) -> Result<u64, SiftError> {
    pg::type_element(a as u32)
}
pub fn relid_has_rls(a: u64) -> Result<u64, SiftError> {
    Ok(u64::from(safety::relid_has_rls_impl(a as u32)?))
}
pub fn btree_family(a: u64) -> Result<u64, SiftError> {
    pg::btree_family(a as u32)
}
pub fn exec_param(a: u64) -> Result<u64, SiftError> {
    checks::exec_param(pg_ptr(a))
}
pub fn rinfos_may_raise(a: u64) -> Result<u64, SiftError> {
    scope_cat_u6(a, 45)
}
pub fn type_is_array(a: u64) -> Result<u64, SiftError> {
    pg::type_is_array(a as u32)
}
pub fn base_expression_relids(a: Root<'_>, b: u64) -> Result<u64, SiftError> {
    expression_operation(a, b, 55)
}
pub fn vars_at_level(a: Option<PgRef<'_, pg_type::Node>>) -> Result<u64, SiftError> {
    let a = a.as_ptr().cast::<PgNode>();
    pg::ast_vars_at_level(a, 1)
}
pub fn planned_dim_may_raise(a: Root<'_>, b: u64) -> Result<u64, SiftError> {
    expression_operation(a, b, 40)
}
pub fn has_param(a: Option<PgRef<'_, pg_type::Node>>) -> Result<u64, SiftError> {
    checks::has_param(crate::pg::opt_abi(a))
}
pub fn jointree_relids(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    pg::ast_jointree_relids(a, 0, 0)
}
pub fn eval_const(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    pg::ast_eval_const(a, ptr::null_mut())
}
pub fn check_stack() -> Result<(), SiftError> {
    pg::ast_check_stack()?;
    Ok(())
}
pub fn set_targetentry_resno(a: NodeOpt<'_>, b: u64) -> Result<(), SiftError> {
    if let Some(dest) = unsafe { a.as_ptr().cast::<pg_type::TargetEntry>().as_mut() } {
        dest.resno = (b) as _;
    }
    Ok(())
}

use crate::pg::planner_node;

use sift_pg_sys::pg as pg_type;
