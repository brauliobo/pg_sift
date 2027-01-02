use crate::pg::NodeOpt;
use crate::plan::fields::child;
use crate::plan::host::client::{arr_rw, struct_size};
use crate::plan::host::exec::leaf::ReScanExprContext;
use crate::plan::host::externs::CreateStandaloneExprContext;
use crate::plan::host::fields::*;
pub use crate::plan::host::pg::{
    allocated, append, ast_check_stack, ast_has_vars, ast_var_clause, clear_tuple, context_alloc, context_zero,
    copy_datum, datum_size, delete_context, drop_slot, float8, free, init_expr, list1, list2, own, reset_context,
    single_slot, small_context, store_virtual,
};
use crate::plan::host::{inlines, pg};
use crate::plan::node::datum::{datum_numeric_nan_res, native_datum_res, result_put_res, vec_datum_res};
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{FreeExprContext, FunctionCall2Coll, fmgr_info_cxt};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as pg_type;
pub fn slot_value(slot: NodeOpt<'_>, att: i64) -> Result<(u64, u64), SiftError> {
    let cell = pg::slot_attr(slot.as_ptr(), att)?;
    Ok((cell.value, cell.is_null))
}
pub fn set_slot_value(slot: NodeOpt<'_>, att: u64, value: u64, is_null: bool) -> Result<(), SiftError> {
    let cells = pg::slot_info(slot.as_ptr(), 0)?;
    arr_rw(cells.values, 8, att, true, value);
    arr_rw(cells.nulls, 1, att, true, u64::from(is_null));
    Ok(())
}
pub fn set_slot_nulls(slot: NodeOpt<'_>) -> Result<(), SiftError> {
    let cells = pg::slot_info(slot.as_ptr(), 0)?;
    unsafe { sift_pg_base::guard::opt_slice_mut(cells.nulls.cast::<u8>(), cells.natts as usize).fill(1) };
    Ok(())
}
#[derive(Debug)]
pub struct ExpressionContext(core::ptr::NonNull<sift_abi::PgExprContext>);
impl ExpressionContext {
    pub fn node(&self) -> crate::pg::NodeOpt<'_> {
        super::super::opt_nodes!(self.0.as_ptr().cast())[0]
    }
}
pub fn expression_context(state: NodeOpt<'_>) -> Result<ExpressionContext, SiftError> {
    let context = if state.is_none() {
        unsafe { pg_try_call(|| CreateStandaloneExprContext()) }?.cast()
    } else {
        pg::expr_context(child!(state, PlanState, state).as_ptr())?
    };
    core::ptr::NonNull::new(context.cast())
        .map(ExpressionContext)
        .ok_or_else(|| SiftError::invariant("null expression context"))
}
pub fn evaluate(expr: NodeOpt<'_>, context: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let result = pg::eval_switch(expr.as_ptr(), context.as_ptr())?;
    Ok((result.value, result.is_null))
}
pub(crate) use crate::plan::host::pg::packed_bytes;
pub fn function_info(context: sift_pg_base::pg::McxtRef<'_>, function: u64) -> Result<PgRef<'_, PgNode>, SiftError> {
    let info = pg::context_zero(context.as_ptr().cast(), struct_size(SZ_FMGRINFO))?;
    unsafe {
        pg_try_call(|| fmgr_info_cxt(function as u32, info.cast(), context.as_ptr().cast()))?;
        sift_pg_base::pg::planner::live(info)
    }
}
fn vec_ref<'a>(vector: NodeOpt<'a>) -> &'a sift_pg_agg_abi::vector::CSiftVec {
    unsafe { &*vector.as_ptr().cast() }
}
pub fn vector_datum(vector: NodeOpt<'_>, row: u64, typid: u64, scale: u64) -> Result<(u64, u64), SiftError> {
    let (value, is_null) = vec_datum_res(vec_ref(vector), row as u16, typid as u32, scale as i32)?;
    Ok((value, u64::from(is_null)))
}
pub fn native_datum(vector: NodeOpt<'_>, row: u64, typid: u64, scale: u64) -> Result<u64, SiftError> {
    Ok(native_datum_res(vec_ref(vector), row as u16, typid as u32, scale as i32)? as u64)
}
pub fn put_result(
    typid: u64,
    vector: NodeOpt<'_>,
    row: u64,
    value: u64,
    expression: NodeOpt<'_>,
) -> Result<(), SiftError> {
    use sift_pg_base::pg::{McxtOps, McxtRef};
    let context = unsafe {
        let expr = &*expression.as_ptr().cast::<sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr>();
        let raw = if expr.result_cx.is_null() {
            (*expr.econtext.cast::<pg_type::ExprContext>()).ecxt_per_tuple_memory.cast()
        } else {
            expr.result_cx
        };
        McxtRef::from_raw(raw.cast())
    };
    let width = crate::plan::node::datum::result_width(typid as u32);
    context.switch(|| {
        result_put_res(
            typid as u32,
            value as usize,
            unsafe { crate::guard::opt_slice_mut(vector.as_ptr().cast(), (row as usize + 1) * width) },
            row as u16,
        )
    })
}
pub fn numeric_nan() -> Result<u64, SiftError> {
    Ok(datum_numeric_nan_res()? as u64)
}
pub use inlines::reset_expr_context as reset_expression_context;
pub fn rescan_expression_context(context: NodeOpt<'_>) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| ReScanExprContext(context.as_ptr().cast())) }?;
    Ok(())
}
pub fn free_expression_context(context: NodeOpt<'_>) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| FreeExprContext(context.as_ptr().cast(), true)) }?;
    Ok(())
}
fn expr_context<'a>(context: NodeOpt<'a>) -> Option<&'a mut pg_type::ExprContext> {
    Some(unsafe { &mut *context?.as_ptr().cast::<pg_type::ExprContext>() })
}
pub fn tuple_memory(context: NodeOpt<'_>) -> sift_pg_base::pg::McxtRef<'_> {
    use sift_pg_base::pg::{McxtOps, McxtRef};
    let memory = crate::plan::fields::field!(context, ExprContext, ecxt_per_tuple_memory);
    unsafe { McxtRef::from_raw(memory.cast()) }
}
pub fn set_scan_tuple(context: NodeOpt<'_>, slot: NodeOpt<'_>) {
    if let Some(c) = expr_context(context) {
        c.ecxt_scantuple = slot.as_ptr().cast();
    }
}
pub fn set_outer_tuple(context: NodeOpt<'_>, slot: NodeOpt<'_>) {
    if let Some(c) = expr_context(context) {
        c.ecxt_outertuple = slot.as_ptr().cast();
    }
}
pub fn values_equal(info: NodeOpt<'_>, collation: u64, left: u64, right: u64) -> Result<bool, SiftError> {
    Ok(unsafe { pg_try_call(|| FunctionCall2Coll(info.as_ptr().cast(), collation as u32, left, right)) }? != 0)
}
pub fn aggregate_item(state: NodeOpt<'_>, index: u64) -> u64 {
    unsafe {
        *(*state.as_ptr().cast::<sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec>()).item.add(index as usize)
            as u64
    }
}
