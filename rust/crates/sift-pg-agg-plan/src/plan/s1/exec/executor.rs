use crate::pg::NodeOpt;
use crate::plan::host::client::{arr_rw, fd_ptr, fd_set_ptr, field_pointer, struct_size};
use crate::plan::host::exec::leaf::ReScanExprContext;
use crate::plan::host::externs::CreateStandaloneExprContext;
use crate::plan::host::fields::*;
pub use crate::plan::host::pg::{
    allocated, append, ast_check_stack, ast_has_vars, ast_var_clause, clear_tuple, context_alloc, context_zero,
    copy_datum, datum_size, delete_context, drop_slot, float8, free, init_expr, list1, list2, own, reset_context,
    single_slot, small_context, store_virtual, template_desc,
};
use crate::plan::host::{inlines, pg};
use crate::plan::node::datum::{datum_numeric_nan_res, native_datum_res, result_put_res, vec_datum_res};
use crate::plan::pb::exports::join::sift_agg_step_open;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{FreeExprContext, FunctionCall2Coll, TupleDescInitEntry, fmgr_info_cxt};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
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
        unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(self.0.as_ptr().cast()) }
    }
}
pub fn expression_context(state: NodeOpt<'_>) -> Result<ExpressionContext, SiftError> {
    let context = if state.is_none() {
        unsafe { pg_try_call(|| CreateStandaloneExprContext()) }?.cast()
    } else {
        pg::expr_context(field_pointer(state.as_ptr(), FD_PLANSTATE_STATE))?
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
pub unsafe fn function_info(
    context: sift_pg_base::pg::McxtRef<'_>,
    function: u64,
) -> Result<PgRef<'_, PgNode>, SiftError> {
    let info = pg::context_zero(context.as_ptr().cast(), struct_size(SZ_FMGRINFO))?;
    unsafe { pg_try_call(|| fmgr_info_cxt(function as u32, info.cast(), context.as_ptr().cast())) }?;
    unsafe { sift_pg_base::pg::planner::live(info) }
}
pub fn vector_datum(vector: NodeOpt<'_>, row: u64, typid: u64, scale: u64) -> Result<(u64, u64), SiftError> {
    let (value, is_null) = vec_datum_res(unsafe { &*vector.as_ptr().cast() }, row as u16, typid as u32, scale as i32)?;
    Ok((value, u64::from(is_null)))
}
pub fn native_datum(vector: NodeOpt<'_>, row: u64, typid: u64, scale: u64) -> Result<u64, SiftError> {
    let vec = unsafe { &*vector.as_ptr().cast::<sift_pg_agg_abi::vector::CSiftVec>() };
    Ok(native_datum_res(vec, row as u16, typid as u32, scale as i32)? as u64)
}
pub fn put_result(
    typid: u64,
    vector: NodeOpt<'_>,
    row: u64,
    value: u64,
    expression: NodeOpt<'_>,
) -> Result<(), SiftError> {
    let results = fd_ptr(expression.as_ptr(), FD_SIFTAGGPGEXPR_RESULT_CX);
    let context = if results.is_null() {
        tuple_memory(unsafe { PgRef::from_raw(fd_ptr(expression.as_ptr(), FD_SIFTAGGPGEXPR_ECONTEXT)) }).as_ptr().cast()
    } else {
        results
    };
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(context.cast()) };
    result_put_res(typid as u32, vector.as_ptr().cast(), row as u16, value as usize)
}
pub fn open_step(state: NodeOpt<'_>, step: NodeOpt<'_>, spec: NodeOpt<'_>) -> Result<(), SiftError> {
    let mut why: *const PgNode = ptr::null();
    unsafe {
        sift_agg_step_open(
            state.as_ptr().cast(),
            PgRef::from_raw(step.as_ptr().cast()),
            1,
            spec.as_ptr().cast(),
            PgRef::from_raw((&raw mut why).cast()),
        )
    }?;
    Ok(())
}
pub fn numeric_nan() -> Result<u64, SiftError> {
    Ok(datum_numeric_nan_res()? as u64)
}
/// # Safety
/// The pointers are live objects of the server.
pub unsafe fn init_attribute(
    desc: NodeOpt<'_>,
    att: u64,
    name: NodeOpt<'_>,
    typid: u64,
    typmod: i64,
) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            TupleDescInitEntry(desc.as_ptr().cast(), att as i16, name.as_ptr().cast(), typid as u32, typmod as i32, 0)
        })
    }?;
    Ok(())
}
pub fn finish_tuple_desc(desc: NodeOpt<'_>) -> Result<(), SiftError> {
    inlines::sift_tupdesc_finalize(desc.as_ptr().cast())
}
pub use inlines::reset_expr_context as reset_expression_context;
/// # Safety
/// The pointers are live objects of the server.
pub unsafe fn rescan_expression_context(context: NodeOpt<'_>) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| ReScanExprContext(context.as_ptr().cast())) }?;
    Ok(())
}
/// # Safety
/// The pointers are live objects of the server.
pub unsafe fn free_expression_context(context: NodeOpt<'_>) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| FreeExprContext(context.as_ptr().cast(), true)) }?;
    Ok(())
}
pub fn tuple_memory(context: NodeOpt<'_>) -> sift_pg_base::pg::McxtRef<'_> {
    use sift_pg_base::pg::{McxtOps, McxtRef};
    unsafe { McxtRef::from_raw(fd_ptr(context.as_ptr(), FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY).cast()) }
}
pub fn set_scan_tuple(context: NodeOpt<'_>, slot: NodeOpt<'_>) {
    fd_set_ptr(context.as_ptr(), FD_EXPRCONTEXT_ECXT_SCANTUPLE, slot.as_ptr());
}
pub fn set_outer_tuple(context: NodeOpt<'_>, slot: NodeOpt<'_>) {
    fd_set_ptr(context.as_ptr(), FD_EXPRCONTEXT_ECXT_OUTERTUPLE, slot.as_ptr());
}
/// # Safety
/// The pointers are live objects of the server.
pub unsafe fn values_equal(info: NodeOpt<'_>, collation: u64, left: u64, right: u64) -> Result<bool, SiftError> {
    Ok(unsafe { pg_try_call(|| FunctionCall2Coll(info.as_ptr().cast(), collation as u32, left, right)) }? != 0)
}
pub fn aggregate_item(state: NodeOpt<'_>, index: u64) -> u64 {
    arr_rw(field_pointer(state.as_ptr(), FD_SIFTAGGEXEC_ITEM), 8, index, false, 0)
}
