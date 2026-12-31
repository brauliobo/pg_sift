//! A dimension compared with a set of values: `dimension = ANY (values)`, `dimension <> ALL (values)`.
use crate::ile::safety::agg_op_strategy;
use crate::plan::abi::scope::{CScopeDimFilter, ScopePlan};
use crate::plan::consts::{AGG_CMP_NE_LONG as AGG_CMP_NE, SIFT_SLDIM_DICT_BYTE as SIFT_SLDIM_DICT};
use crate::plan::cost::scope::sift_rs_scope_dim_set_elem_ok;
use crate::plan::scope::dim_compose::scalar_dim;
use crate::plan::scope::dim_map::add_dim_filter;
use crate::plan::scope::keys_cube::keys::runtime_stable_expr;
use crate::plan::scope::pg_leaf::{lappend, list_len, p2u, u2p};
use core::ffi::c_char;
use sift_abi::pg::{BTEQUAL_STRATEGY_NUMBER, TEXTOID};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{exprs, guard};
use sift_pg_sys::pg::{self, FuncExpr, Node, ScalarArrayOpExpr};

/// A dimension filter that compares with a set.
pub const IN_SET: u8 = 7;

/// The text dimension under a call that gives the same text for the same value.
fn mapped_dim(
    plan: &ScopePlan<'_>,
    value: PgRef<'_, Node>,
    kind: &mut u8,
) -> Result<Option<(i32, u32, u32)>, SiftError> {
    let call = value.cast::<FuncExpr>().filter(|call| call.funcresulttype() == TEXTOID && !call.funcretset());
    let Some(call) = call.filter(|call| call.args().len() == 1) else {
        return Ok(None);
    };
    let function = call.funcid();
    // SAFETY: a call names an existing function.
    let pure = guard(|| unsafe {
        pg::func_volatile(function) == pg::PROVOLATILE_IMMUTABLE as c_char && pg::func_strict(function)
    })?;
    let argument = call.args().get(0).and_then(exprs::unrelabeled);
    let (true, Some(argument)) = (pure, argument) else {
        return Ok(None);
    };
    let dim = scalar_dim(plan, argument.as_ptr().cast(), kind)?;
    Ok((dim >= 0 && *kind == SIFT_SLDIM_DICT).then_some((dim, function, call.inputcollid())))
}

pub fn compile_dim_set(plan: &mut ScopePlan<'_>, test: PgRef<'_, ScalarArrayOpExpr>) -> Result<bool, SiftError> {
    let args = test.args();
    let (Some(value), Some(set)) = (args.get(0), args.get(1)) else {
        return Ok(false);
    };
    let (Some(value), Some(set)) = (exprs::unrelabeled(value), exprs::unrelabeled(set)) else {
        return Ok(false);
    };
    let wanted = if test.use_or() { i64::from(BTEQUAL_STRATEGY_NUMBER) } else { AGG_CMP_NE };
    let (operator, typid) = (test.opno(), exprs::type_of(Some(value))?);
    // SAFETY: an expression names an existing operator.
    let strategy = guard(|| unsafe { agg_op_strategy(operator, typid) })?;
    if i64::from(strategy) != wanted || !runtime_stable_expr(set.as_ptr().cast())? {
        return Ok(false);
    }
    let mut kind = 0;
    let dim = scalar_dim(plan, value.as_ptr().cast(), &mut kind)?;
    let found = if dim >= 0 { Some((dim, 0, 0)) } else { mapped_dim(plan, value, &mut kind)? };
    let Some((dim, funcid, collid)) = found else {
        return Ok(false);
    };
    let (array, collation) = (exprs::type_of(Some(set))?, test.inputcollid());
    // SAFETY: the two are the type of an expression and the collation of an operator.
    let (element, deterministic) = guard(|| unsafe {
        (pg::get_element_type(array), collation != 0 && pg::get_collation_isdeterministic(collation))
    })?;
    if !sift_rs_scope_dim_set_elem_ok(u8::from(kind == SIFT_SLDIM_DICT), element, collation != 0, deterministic) {
        return Ok(false);
    }
    plan.dim_set_exprs = u2p(lappend(p2u(plan.dim_set_exprs), p2u(set.as_ptr()))?);
    let position = list_len(p2u(plan.dim_set_exprs))? - 1;
    add_dim_filter(
        plan,
        CScopeDimFilter {
            dim,
            op: IN_SET,
            neg: (!test.use_or()).into(),
            ival: position.into(),
            str_idx: 0,
            funcid,
            collid,
        },
    );
    Ok(true)
}
