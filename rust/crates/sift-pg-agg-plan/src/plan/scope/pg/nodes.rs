#![cfg(feature = "host-pg")]
mod plan_fields;
use super::*;
use crate::abi::consts::PVC_RECURSE_PLACEHOLDERS;
use crate::ile::safety;
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set;
use crate::plan::host::inlines::host_op;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{inspect, pg};
use crate::plan::join::pg::p_u64;
use crate::plan::join::pg::u64_p;
use crate::plan::scope::pg_leaf;
use core::ffi::c_void;
pub use plan_fields::*;
use sift_abi::PgNode;
use sift_plan_ir::pg_ast::PgPtr;
pub fn type_class(a: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];

    out[0] = checks::type_class(a)?;
    Ok(out)
}
pub fn rel_security_ok(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();
    let pa = a;
    let pb = b;
    host_op!(
        ap,
        scope_catalog,
        u = [6, u64_p(a), 37],
        i = [6],
        p = [pa, pb]
    )?;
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
    host_op!(
        ap,
        scope_catalog,
        u = [6, a, sub],
        i = [6],
        p = [pa.cast(), core::ptr::null_mut::<PgNode>()]
    )?;
    Ok(ap.action)
}
fn unnest_plan_u10(a: u64, sub: i64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApUnnestPlan::default();
    let pa = p_u64::<c_void>(a);
    host_op!(
        ap,
        unnest_plan,
        u = [10],
        i = [sub],
        p = [pa.cast::<PgNode>()]
    )?;
    Ok(ap.action)
}
pub fn collation_deterministic(a: u64) -> Result<u64, SiftError> {
    scope_cat_u6(a, 13)
}
pub fn base_expression_relids(a: *mut PgNode, b: u64) -> Result<u64, SiftError> {
    expression_operation(a, b, 55)
}
pub fn varnos(a: *mut PgNode, b: u64) -> Result<u64, SiftError> {
    let pa = a;
    let pb = p_u64::<c_void>(b);
    Ok(u64_p(pg::ast_varnos(pb.cast(), pa)?))
}
pub fn node_quiet(a: u64) -> Result<u64, SiftError> {
    unnest_plan_u10(a, 1)
}
pub fn query_reads_rls(a: *mut PgNode) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApUnnestPlan::default();
    let pa = a;

    host_op!(ap, unnest_plan, u = [10], i = [12], p = [pa])?;
    Ok(ap.action)
}
pub fn volatile(a: *mut PgNode) -> Result<u64, SiftError> {
    let pa = a;

    Ok(pg::ast_volatile(pa)?)
}
pub fn vars_at_level(a: *mut PgNode) -> Result<u64, SiftError> {
    let pa = a;

    Ok(pg::ast_vars_at_level(pa, 1)?)
}
pub fn query_raises(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(checks::query_raises(a)?)
}
pub fn planned_query_may_raise(a: *mut PgNode) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();
    let pa = a;
    let pb = core::ptr::null_mut();
    host_op!(
        ap,
        scope_catalog,
        u = [6, u64_p(a), 41],
        i = [6],
        p = [pa, pb]
    )?;
    Ok(ap.action)
}
pub fn planned_rinfos_may_raise(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApUnnestPlan::default();
    let pa = a;
    let pb = b;
    host_op!(ap, unnest_plan, u = [10], i = [7], p = [pa, pb])?;
    Ok(ap.action)
}
pub fn subplans(a: *mut PgNode) -> Result<u64, SiftError> {
    let pa = a;

    Ok(pg::ast_subplans(pa)?)
}
pub fn planned_dim_may_raise(a: *mut PgNode, b: u64) -> Result<u64, SiftError> {
    expression_operation(a, b, 40)
}
pub fn rel_has_placeholder(a: *mut PgNode, b: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();
    let pa = a;
    let pb = p_u64::<c_void>(b);
    host_op!(
        ap,
        scope_catalog,
        u = [6, b, 54],
        i = [6],
        p = [pa, pb.cast()]
    )?;
    Ok(ap.action)
}
pub fn operator_strategy(a: u64, b: u64) -> Result<u64, SiftError> {
    let ap = pg::operator_strategy(a, b)?;
    Ok(ap)
}
pub fn node_alone(a: u64) -> Result<u64, SiftError> {
    unnest_plan_u10(a, 2)
}
pub fn operator_info(a: u64) -> Result<u64, SiftError> {
    let ap = pg::operator_info(a)?;

    Ok(ap.function)
}
pub fn default_operator_strategy(a: u64, b: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApUnnestPlan::default();

    host_op!(ap, unnest_plan, u = [10, a, b], i = [5])?;
    Ok(ap.action)
}
pub fn deterministic(a: u64) -> Result<u64, SiftError> {
    let ap = pg::deterministic(a as u32)?;
    Ok(ap)
}
pub fn implied(a: u64, b: u64) -> Result<u64, SiftError> {
    let pa = p_u64::<c_void>(a);
    let pb = p_u64::<c_void>(b);
    Ok(pg::ast_implied(pa.cast(), pb.cast(), 0)?)
}
pub fn ands_explicit(a: u64) -> Result<*mut PgNode, SiftError> {
    let pa = p_u64::<c_void>(a);

    Ok(pg::ast_ands_explicit(pa.cast())?)
}
pub fn type_collatable(a: u64) -> Result<u64, SiftError> {
    Ok(pg::type_collatable(a as u32)? | (pg::type_byval(a as u32)? << 1))
}
pub fn pull_vars(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let pa = a;

    Ok(ap_host::pull_vars(pa, PVC_RECURSE_PLACEHOLDERS)?)
}
pub fn keymap_type(a: u64) -> Result<u64, SiftError> {
    scope_cat_u6(a, 32)
}
pub fn has_vars(a: *mut PgNode) -> Result<u64, SiftError> {
    let pa = a;

    Ok(pg::ast_has_vars(pa)?)
}
pub fn agg(a: *mut PgNode) -> Result<u64, SiftError> {
    let pa = a;

    let ca = pg::ast_agg(pa)?;
    if ca != 0 {
        Ok(1)
    } else {
        Ok(pg::ast_window(pa)?)
    }
}
pub fn lookup_subplan_ok(a: u64, b: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();
    let pa = p_u64::<c_void>(a);
    let pb = p_u64::<c_void>(b);
    host_op!(
        ap,
        scope_catalog,
        u = [6, a, 46],
        i = [6],
        p = [pa.cast::<PgNode>(), pb.cast::<PgNode>()]
    )?;
    Ok(ap.action)
}
pub fn guc_independent_type(a: u64) -> Result<u64, SiftError> {
    scope_cat_u6(a, 31)
}
pub fn mutable(a: *mut PgNode) -> Result<u64, SiftError> {
    let pa = a;

    Ok(pg::ast_mutable(pa)?)
}
pub fn has_param(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(checks::has_param(PgPtr::new(a))?)
}
pub fn planned_raises(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    if !a.is_null() {
        checks::planned_raises(PgPtr::new(a), PgPtr::new(b))
    } else {
        checks::may_raise(PgPtr::new(b))
    }
}
pub fn operator_strict(a: u64) -> Result<u64, SiftError> {
    let ap = pg::operator_info(a)?;

    Ok(ap.strict)
}
pub fn refuted(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    let pa = a;
    let pb = b;
    Ok(pg::ast_refuted(pa, pb, 0)?)
}
pub fn plain_var(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(checks::plain_var(a)?)
}
pub fn jointree_relids(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let pa = a;

    Ok(pg::ast_jointree_relids(pa, 0, 0)?)
}
pub fn ands_implicit(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let pa = a;

    if a.is_null() {
        Ok(core::ptr::null_mut())
    } else if node_tags(pa, false).1 == 20 {
        Ok(a)
    } else {
        Ok(pg::ast_ands_implicit(pa)?)
    }
}
pub fn operator_commutator(a: u64) -> Result<u64, SiftError> {
    let ap = pg::operator_info(a)?;

    Ok(ap.commutator)
}
pub fn type_element(a: u64) -> Result<u64, SiftError> {
    Ok(pg::type_element(a as u32)?)
}
pub fn relid_has_rls(a: u64) -> Result<u64, SiftError> {
    Ok(u64::from(safety::relid_has_rls_impl(a as u32)?))
}
pub fn strip_zero_interval(a: u64) -> Result<u64, SiftError> {
    scope_cat_u6(a, 50)
}
pub fn btree_family(a: u64) -> Result<u64, SiftError> {
    let ap = pg::btree_family(a as u32)?;
    Ok(ap)
}
pub fn eval_const(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let pa = a;

    Ok(pg::ast_eval_const(pa, ptr::null_mut())?)
}
pub fn pathkeys_contained(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    let pa = a;
    let pb = b;
    let ap = pg::pathkeys_contained(pa, pb)?;
    Ok(ap)
}
pub fn parallel_safe(a: *mut PgNode, b: u64) -> Result<u64, SiftError> {
    let pa = a;
    let pb = p_u64::<c_void>(b);
    let ap = pg::parallel_safe(pa, pb.cast())?;
    Ok(ap)
}
pub fn exec_param(a: u64) -> Result<u64, SiftError> {
    Ok(checks::exec_param(pg_ptr(a))?)
}
pub fn rinfos_may_raise(a: u64) -> Result<u64, SiftError> {
    scope_cat_u6(a, 45)
}
pub fn type_len(a: u64) -> Result<u64, SiftError> {
    let ap = pg::type_len(a as u32)?;
    Ok(ap as u64)
}
pub fn type_is_array(a: u64) -> Result<u64, SiftError> {
    Ok(pg::type_is_array(a as u32)?)
}
pub fn strip_coercions(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let pa = a;

    Ok(pg::ast_strip_coercions(pa)?)
}
pub fn type_native(a: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApUnnestPlan::default();

    host_op!(ap, unnest_plan, u = [12, 59, a])?;
    Ok(ap.action)
}
pub fn check_stack() -> Result<(), SiftError> {
    pg::ast_check_stack()?;
    Ok(())
}
pub fn scope_expr(a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApUnnestPlan::default();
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
        16 | 44 => {
            host_op!(
                ap,
                unnest_plan,
                u = [10],
                i = [if c == 16 { 1 } else { 2 }],
                p = [pa.cast::<PgNode>()]
            )?;
            Ok(ap.action)
        }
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
        23 => {
            let ap = pg::operator_strategy(a, b)?;
            Ok(ap)
        }
        24 => {
            let ap = pg::btree_family(a as u32)?;
            Ok(ap)
        }
        25 => {
            let ap = pg::family_proc(a, b, b, 1)?;
            Ok(ap)
        }
        26 => checks::plain_var(a as usize as *mut PgNode),
        27 => {
            host_op!(ap, unnest_plan, u = [10, a, b], i = [5])?;
            Ok(ap.action)
        }
        28 => {
            let ap = pg::function_info(a)?;
            Ok(ap.volatility & 0xFF)
        }
        29 => {
            let ap = pg::deterministic(a as u32)?;
            Ok(ap)
        }
        30 => {
            let ca = pg::ast_agg(pa.cast())?;
            if ca != 0 {
                Ok(1)
            } else {
                Ok(pg::ast_window(pa.cast())?)
            }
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
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let arg = fd_get(n.cast(), FD_COERCEVIAIO_ARG);
    let rt = fd_get(n.cast(), FD_COERCEVIAIO_RESULTTYPE);
    let rc = fd_get(n.cast(), FD_COERCEVIAIO_RESULTCOLLID);
    Ok((arg, rt, rc))
}
pub fn func_expr_fields(a: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let fields = FUNC_EXPR_FIELDS;
    let [args, id, detail, coll, input] = fd_batch(n.cast(), fields);
    Ok((args, id, detail, coll | (input << 32)))
}
pub fn aggref_args_fields(a: *mut PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = a as *const PgNode;
    let args = fd_get(n, FD_AGGREF_ARGS);
    let flt = fd_get(n, FD_AGGREF_AGGFILTER);
    let ty = fd_get(n, FD_AGGREF_AGGTYPE);
    let ic = fd_get(n, FD_AGGREF_INPUTCOLLID);
    let ds = fd_ptr(n, FD_AGGREF_AGGDISTINCT);
    let ord = fd_ptr(n, FD_AGGREF_AGGORDER);
    let st = fd_get(n, FD_AGGREF_AGGSTAR);
    Ok((
        args,
        flt,
        ty | (ic << 32),
        u64::from(!ds.is_null()) | (u64::from(!ord.is_null()) << 1) | (u64::from(st != 0) << 2),
    ))
}
pub fn setoperationstmt_op_fields(a: *mut PgNode) -> Result<[u64; 4], SiftError> {
    let n = a as *const PgNode;
    let sop = fd_get(n, FD_SETOPERATIONSTMT_OP);
    let all = fd_get(n, FD_SETOPERATIONSTMT_ALL);
    let l = fd_get(n, FD_SETOPERATIONSTMT_LARG);
    let r = fd_get(n, FD_SETOPERATIONSTMT_RARG);
    Ok([u64::from(sop == 1) | (u64::from(all != 0) << 1), l, r, 0])
}
pub fn rangetblref_rtindex(a: u64) -> Result<u64, SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    Ok(fd_get(n.cast(), FD_RANGETBLREF_RTINDEX))
}
pub fn appendrelinfo_parent_relid_fields(a: *mut PgNode) -> Result<(u64, u64), SiftError> {
    let n = a as *const PgNode;
    let pr = fd_get(n, FD_APPENDRELINFO_PARENT_RELID);
    let cr = fd_get(n, FD_APPENDRELINFO_CHILD_RELID);
    Ok((pr, cr))
}
pub fn commontableexpr_ctename_fields(a: u64) -> Result<(u64, u64, u64), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let nm = fd_get(n.cast(), FD_COMMONTABLEEXPR_CTENAME);
    let rc = fd_get(n.cast(), FD_COMMONTABLEEXPR_CTERECURSIVE);
    let q = fd_get(n.cast(), FD_COMMONTABLEEXPR_CTEQUERY);
    Ok((nm, u64::from(rc != 0), q))
}
pub fn restrict_info_fields(a: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let cl = fd_get(n.cast(), FD_RESTRICTINFO_CLAUSE);
    let pc = fd_get(n.cast(), FD_RESTRICTINFO_PSEUDOCONSTANT);
    let rr = fd_get(n.cast(), FD_RESTRICTINFO_REQUIRED_RELIDS);
    let sl = fd_get(n.cast(), FD_RESTRICTINFO_SECURITY_LEVEL);
    Ok((cl, u64::from(pc != 0), rr, sl))
}
pub fn string_value(a: u64) -> Result<*mut PgNode, SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    Ok(inspect::string_value(n.cast_mut().cast_const().cast()))
}
pub fn op_expr_fields(a: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let fields = OPER_EXPR_FIELDS;
    let [args, id, detail, coll, input] = fd_batch(n.cast(), fields);
    Ok((args, id, detail, coll | (input << 32)))
}
pub fn boolexpr_args_fields(a: u64) -> Result<(u64, u64), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let args = fd_get(n.cast(), FD_BOOLEXPR_ARGS);
    let bop = fd_get(n.cast(), FD_BOOLEXPR_BOOLOP);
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
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let arg = fd_get(n.cast(), FD_NULLTEST_ARG);
    let nt = fd_get(n.cast(), FD_NULLTEST_NULLTESTTYPE);
    let ir = fd_get(n.cast(), FD_NULLTEST_ARGISROW);
    Ok((arg, u64::from(nt != 0), u64::from(ir != 0)))
}
pub fn target_entry_fields(a: u64) -> Result<(u64, u64), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let ex = fd_get(n.cast(), FD_TARGETENTRY_EXPR);
    let rj = fd_get(n.cast(), FD_TARGETENTRY_RESJUNK);
    Ok((ex, u64::from(rj != 0)))
}
pub fn subplan_paramids(a: *mut PgNode) -> Result<u64, SiftError> {
    let n = a as *const PgNode;
    Ok(fd_get(n, FD_SUBPLAN_PARAMIDS))
}
pub fn alternativesubplan_subplans(a: u64) -> Result<u64, SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    Ok(fd_get(n.cast(), FD_ALTERNATIVESUBPLAN_SUBPLANS))
}
pub fn rangetblfunction_funcexpr_fields(a: *mut PgNode) -> Result<(u64, u64, u64), SiftError> {
    let n = a as *const PgNode;
    let fe = fd_get(n, FD_RANGETBLFUNCTION_FUNCEXPR);
    let cn = fd_get(n, FD_RANGETBLFUNCTION_FUNCCOLNAMES);
    let ct = fd_get(n, FD_RANGETBLFUNCTION_FUNCCOLTYPES);
    Ok((fe, cn, ct))
}
pub fn casetestexpr_collation(a: *mut PgNode) -> Result<u64, SiftError> {
    let n = a as *const PgNode;
    Ok(fd_get(n, FD_CASETESTEXPR_COLLATION))
}
pub fn scalar_array_op_fields(a: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let args = fd_get(n.cast(), FD_SCALARARRAYOPEXPR_ARGS);
    let on = fd_get(n.cast(), FD_SCALARARRAYOPEXPR_OPNO);
    let uo = fd_get(n.cast(), FD_SCALARARRAYOPEXPR_USEOR);
    let ic = fd_get(n.cast(), FD_SCALARARRAYOPEXPR_INPUTCOLLID);
    Ok((args, on, u64::from(uo != 0), ic))
}
pub fn minmaxexpr_minmaxcollid_fields(a: *mut PgNode) -> Result<u64, SiftError> {
    let n = a as *const PgNode;
    let mc = fd_get(n, FD_MINMAXEXPR_MINMAXCOLLID);
    let ic = fd_get(n, FD_MINMAXEXPR_INPUTCOLLID);
    Ok(mc | (ic << 32))
}
pub fn rowcompareexpr_inputcollids(a: *mut PgNode) -> Result<u64, SiftError> {
    let n = a as *const PgNode;
    Ok(fd_get(n, FD_ROWCOMPAREEXPR_INPUTCOLLIDS))
}
pub fn arrayexpr_elements(a: *mut PgNode) -> Result<u64, SiftError> {
    let n = a as *const PgNode;
    Ok(fd_get(n, FD_ARRAYEXPR_ELEMENTS))
}
pub fn fromexpr_fromlist_fields(a: u64) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let fl = fd_ptr(n.cast(), FD_FROMEXPR_FROMLIST);
    let ql = fd_ptr(n.cast(), FD_FROMEXPR_QUALS);
    Ok((fl, ql))
}
pub fn joinexpr_jointype_fields(a: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let jt = fd_get(n.cast(), FD_JOINEXPR_JOINTYPE);
    let al = fd_get(n.cast(), FD_JOINEXPR_ALIAS);
    let rti = fd_get(n.cast(), FD_JOINEXPR_RTINDEX);
    let l = fd_get(n.cast(), FD_JOINEXPR_LARG);
    let r = fd_get(n.cast(), FD_JOINEXPR_RARG);
    let q = fd_get(n.cast(), FD_JOINEXPR_QUALS);
    let jc = match jt {
        0 => 0,
        1 => 1,
        4 => 4,
        5 => 5,
        _ => 99,
    };
    Ok((
        jc | (u64::from(al != 0) << 8) | ((rti & 0xFFFF_FFFF) << 16),
        l,
        r,
        q,
    ))
}
pub fn coalesceexpr_args(a: *mut PgNode) -> Result<u64, SiftError> {
    let n = a as *const PgNode;
    Ok(fd_get(n, FD_COALESCEEXPR_ARGS))
}
pub fn set_targetentry_resno(a: *mut PgNode, b: u64) -> Result<(), SiftError> {
    fd_set(a, FD_TARGETENTRY_RESNO, b);
    Ok(())
}
pub fn descending(a: u64) -> Result<(u64, u64, u64), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let ec = fd_get(n.cast(), FD_PATHKEY_PK_ECLASS);
    let opf = fd_get(n.cast(), FD_PATHKEY_PK_OPFAMILY);
    let nf = fd_get(n.cast(), FD_PATHKEY_PK_NULLS_FIRST);
    let desc = inspect::descending(n.cast_mut().cast_const().cast());
    Ok((ec, opf, u64::from(nf != 0) | (u64::from(desc != 0) << 1)))
}
pub fn param_paramkind_fields(a: *mut PgNode) -> Result<u64, SiftError> {
    let n = a as *const PgNode;
    let pk = fd_get(n, FD_PARAM_PARAMKIND);
    Ok(if pk <= 2 { pk } else { 99 })
}
pub fn sortgroupclause_sortop_fields(a: u64) -> Result<(u64, u64), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let so = fd_get(n.cast(), FD_SORTGROUPCLAUSE_SORTOP);
    let nf = fd_get(n.cast(), FD_SORTGROUPCLAUSE_NULLS_FIRST);
    Ok((so, u64::from(nf != 0)))
}
pub fn integer_value(a: u64) -> Result<u64, SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    Ok(inspect::integer_value(n.cast_mut().cast_const().cast()))
}
pub fn boolean_value(a: u64) -> Result<u64, SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    Ok(inspect::boolean_value(n.cast_mut().cast_const().cast()))
}
pub fn restrictinfo_left_relids_fields(a: *mut PgNode) -> Result<(u64, u64), SiftError> {
    let n = a as *const PgNode;
    let lr = fd_get(n, FD_RESTRICTINFO_LEFT_RELIDS);
    let rr = fd_get(n, FD_RESTRICTINFO_RIGHT_RELIDS);
    Ok((lr, rr))
}
pub fn placeholdervar_phrels(a: *mut PgNode) -> Result<u64, SiftError> {
    let n = a as *const PgNode;
    Ok(fd_get(n, FD_PLACEHOLDERVAR_PHRELS))
}
pub fn float_value(a: u64) -> Result<u64, SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    Ok(inspect::float_value(n.cast_mut().cast_const().cast()))
}
pub fn scope_node(n: *mut PgNode, kind: i32) -> Result<[u64; 4], SiftError> {
    Ok(match kind {
        1 | 2 => {
            let fields = if kind == 1 {
                OPER_EXPR_FIELDS
            } else {
                FUNC_EXPR_FIELDS
            };
            let [args, id, detail, collation, input] = fd_batch(n, fields);
            [args, id, detail, collation | (input << 32)]
        }
        3 => {
            let fields = [
                FD_COERCEVIAIO_ARG,
                FD_COERCEVIAIO_RESULTTYPE,
                FD_COERCEVIAIO_COERCEFORMAT,
                FD_COERCEVIAIO_RESULTCOLLID,
            ];
            let [arg, typid, format, collation] = fd_batch(n, fields);
            let format = match format {
                0 => 1,
                2 => 2,
                1 => 3,
                _ => 0,
            };
            [arg, typid, format, collation]
        }
        4 => {
            let fields = [
                FD_CASEEXPR_ARG,
                FD_CASEEXPR_ARGS,
                FD_CASEEXPR_DEFRESULT,
                FD_CASEEXPR_CASETYPE,
                FD_CASEEXPR_CASECOLLID,
            ];
            let [arg, arms, default, typid, collation] = fd_batch(n, fields);
            [arg, arms, default, typid | (collation << 32)]
        }
        5 => fields(n, [FD_CASEWHEN_EXPR, FD_CASEWHEN_RESULT]),
        6 => {
            let [args, operator] = fd_batch(n, [FD_BOOLEXPR_ARGS, FD_BOOLEXPR_BOOLOP]);
            [args, operator.min(2), 0, 0]
        }
        7 => fields(
            n,
            [
                FD_NULLTEST_ARG,
                FD_NULLTEST_NULLTESTTYPE,
                FD_NULLTEST_ARGISROW,
            ],
        ),
        8 => fields(n, [FD_BOOLEANTEST_ARG]),
        9 => fields(n, [FD_COALESCEEXPR_ARGS]),
        10 => fields(n, [FD_RELABELTYPE_ARG]),
        11 => fields(
            n,
            [
                FD_TARGETENTRY_EXPR,
                FD_TARGETENTRY_RESNO,
                FD_TARGETENTRY_RESJUNK,
                FD_TARGETENTRY_RESSORTGROUPREF,
            ],
        ),
        12 => fields(
            n,
            [
                FD_RESTRICTINFO_CLAUSE,
                FD_RESTRICTINFO_PSEUDOCONSTANT,
                FD_RESTRICTINFO_REQUIRED_RELIDS,
                FD_RESTRICTINFO_SECURITY_LEVEL,
            ],
        ),
        13 => fields(n, [FD_FROMEXPR_FROMLIST, FD_FROMEXPR_QUALS]),
        14 => fields(n, [FD_RANGETBLREF_RTINDEX]),
        15 => fields(
            n,
            [
                FD_SCALARARRAYOPEXPR_ARGS,
                FD_SCALARARRAYOPEXPR_OPNO,
                FD_SCALARARRAYOPEXPR_USEOR,
                FD_SCALARARRAYOPEXPR_INPUTCOLLID,
            ],
        ),
        16 => {
            let subselect = fd_ptr(n, FD_SUBLINK_SUBSELECT);
            let is_query = !subselect.is_null() && node_tags(subselect, false).1 == 1;
            let [kind, body, test] = fd_batch(
                n,
                [
                    FD_SUBLINK_SUBLINKTYPE,
                    FD_SUBLINK_SUBSELECT,
                    FD_SUBLINK_TESTEXPR,
                ],
            );
            [kind, body, test, u64::from(is_query)]
        }
        17 => {
            let (args, filter, types, flags) = aggref_args_fields(n)?;
            [args, filter, types, flags]
        }
        19 => {
            let (kind, left, right, quals) = joinexpr_jointype_fields(u64_p(n))?;
            [kind, left, right, quals]
        }
        20 => {
            let [kind, id, typid] = fd_batch(
                n,
                [FD_PARAM_PARAMKIND, FD_PARAM_PARAMID, FD_PARAM_PARAMTYPE],
            );
            [if kind <= 2 { kind } else { 99 }, id, typid, 0]
        }
        21 => {
            let (kind, left, right) = specialjoininfo_jointype_fields(u64_p(n))?;
            [kind, left, right, fd_get(n, FD_SPECIALJOININFO_OJRELID)]
        }
        _ => fields(n, [FD_ARRAYEXPR_ELEMENTS]),
    })
}
pub fn fields<const N: usize>(node: *mut PgNode, ids: [u16; N]) -> [u64; 4] {
    let mut out = [0; 4];
    out[..N].copy_from_slice(&fd_batch(node, ids));
    out
}
pub fn pathtarget_exprs(a: u64) -> Result<u64, SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    Ok(fd_get(n.cast(), FD_PATHTARGET_EXPRS))
}
const OPER_EXPR_FIELDS: [u16; 5] = [
    FD_OPEXPR_ARGS,
    FD_OPEXPR_OPNO,
    FD_OPEXPR_OPFUNCID,
    FD_OPEXPR_OPCOLLID,
    FD_OPEXPR_INPUTCOLLID,
];
const FUNC_EXPR_FIELDS: [u16; 5] = [
    FD_FUNCEXPR_ARGS,
    FD_FUNCEXPR_FUNCID,
    FD_FUNCEXPR_FUNCRESULTTYPE,
    FD_FUNCEXPR_FUNCCOLLID,
    FD_FUNCEXPR_INPUTCOLLID,
];
fn expression_operation(node: *mut PgNode, other: u64, operation: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApScopeCatalog::default();
    host_op!(
        ap,
        scope_catalog,
        u = [6, u64_p(node), operation],
        i = [6],
        p = [node, p_u64::<sift_abi::PgNode>(other).cast()]
    )?;
    Ok(ap.action)
}
