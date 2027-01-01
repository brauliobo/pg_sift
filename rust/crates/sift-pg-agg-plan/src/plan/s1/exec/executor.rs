use crate::pg::NodeOpt;
use crate::plan::host::client::{arr_rw, fd_ptr, fd_set, fd_set_ptr, field_pointer, struct_size};
use crate::plan::host::exec::leaf::ReScanExprContext;
use crate::plan::host::externs::CreateStandaloneExprContext;
use crate::plan::host::fields::*;
pub use crate::plan::host::pg::{
    allocated, append, ast_check_stack, ast_has_vars, ast_var_clause, clear_tuple, context_alloc, context_zero,
    copy_datum, datum_size, delete_context, drop_slot, float8, free, init_expr, list1, list2, own, reset_context,
    single_slot, small_context, store_virtual, template_desc,
};
use crate::plan::host::{inlines, invoke, operations, pg, snapshot};
use crate::plan::node::datum::{datum_numeric_nan_res, native_datum_res, result_put_res, vec_datum_res};
use crate::plan::order::bsort::{
    bsort_begin_tuple_impl, bsort_finish_impl, bsort_put_raw_impl, bsort_put_slot_impl, sift_bsort_end,
};
use crate::plan::order::bsort_cursor::{bsort_get_slot_impl, bsort_next_raw_impl, bsort_skip_impl};
use crate::plan::pb::exports::join::sift_agg_step_open;
use crate::plan::s1::op_e;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{
    BufFileCreateTemp, FreeExprContext, FunctionCall2Coll, TupleDescInitEntry, fmgr_info_cxt,
};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
pub fn slot_value(slot: *mut PgNode, att: i64) -> Result<(u64, u64), SiftError> {
    let cell = pg::slot_attr(slot, att)?;
    Ok((cell.value, cell.is_null))
}
pub fn set_slot_value(slot: *mut PgNode, att: u64, value: u64, is_null: bool) -> Result<(), SiftError> {
    let cells = pg::slot_info(slot, 0)?;
    arr_rw(cells.values, 8, att, true, value);
    arr_rw(cells.nulls, 1, att, true, u64::from(is_null));
    Ok(())
}
pub fn set_slot_nulls(slot: *mut PgNode) -> Result<(), SiftError> {
    let cells = pg::slot_info(slot, 0)?;
    unsafe { sift_pg_base::guard::opt_slice_mut(cells.nulls.cast::<u8>(), cells.natts as usize).fill(1) };
    Ok(())
}
pub fn expression_context(state: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    if state.is_null() {
        unsafe { pg_try_call(|| CreateStandaloneExprContext()) }.map(|p| p.cast::<PgNode>())
    } else {
        pg::expr_context(field_pointer(state, FD_PLANSTATE_STATE))
    }
}
pub fn evaluate(expr: *mut PgNode, context: *mut PgNode) -> Result<(u64, u64), SiftError> {
    let result = pg::eval_switch(expr, context)?;
    Ok((result.value, result.is_null))
}
pub fn packed_bytes(value: u64) -> Result<(*mut PgNode, u64), SiftError> {
    let packed = pg::packed_bytes(value)?;
    Ok((packed.data, packed.len))
}
pub unsafe fn function_info(context: NodeOpt<'_>, function: u64) -> Result<*mut PgNode, SiftError> {
    let info = pg::context_zero(context.as_ptr(), struct_size(SZ_FMGRINFO))?;
    unsafe { pg_try_call(|| fmgr_info_cxt(function as u32, info.cast(), context.as_ptr().cast())) }?;
    Ok(info)
}
pub fn vector_datum(vector: *mut PgNode, row: u64, typid: u64, scale: u64) -> Result<(u64, u64), SiftError> {
    let (value, is_null) = vec_datum_res(unsafe { &*vector.cast() }, row as u16, typid as u32, scale as i32)?;
    Ok((value, u64::from(is_null)))
}
pub fn native_datum(vector: *mut PgNode, row: u64, typid: u64, scale: u64) -> Result<u64, SiftError> {
    let vec = unsafe { &*vector.cast::<sift_pg_agg_abi::vector::CSiftVec>() };
    Ok(native_datum_res(vec, row as u16, typid as u32, scale as i32)? as u64)
}
pub fn put_result(
    typid: u64,
    vector: *mut PgNode,
    row: u64,
    value: u64,
    expression: *mut PgNode,
) -> Result<(), SiftError> {
    let results = fd_ptr(expression, FD_SIFTAGGPGEXPR_RESULT_CX);
    let context = if results.is_null() { tuple_memory(fd_ptr(expression, FD_SIFTAGGPGEXPR_ECONTEXT)) } else { results };
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(context.cast()) };
    result_put_res(typid as u32, vector.cast(), row as u16, value as usize)
}
pub fn open_step(state: *mut PgNode, step: *mut PgNode, spec: *mut PgNode) -> Result<(), SiftError> {
    let mut why: *const PgNode = ptr::null();
    unsafe {
        sift_agg_step_open(
            state.cast(),
            PgRef::from_raw(step.cast()),
            1,
            spec.cast(),
            PgRef::from_raw((&raw mut why).cast()),
        )
    }?;
    Ok(())
}
pub fn step_runs(
    step: *mut PgNode,
    vector: *mut PgNode,
    selection: *mut PgNode,
    heads: *mut PgNode,
    runs: *mut PgNode,
) -> Result<u64, SiftError> {
    let mut args = crate::plan::host::operations::ApStarExec::default().ptrs((step, vector, selection, heads, runs));
    args.kind = 11;
    Ok(op_e(operations::star_exec, 1, args)?.action)
}
pub fn bind_input_column(
    bind: NodeOpt<'_>,
    context: NodeOpt<'_>,
    att: u64,
    typid: u64,
    scale: i64,
) -> Result<*mut PgNode, SiftError> {
    let mut args = crate::plan::host::operations::ApStarExec::default().ptrs((bind.as_ptr(), context.as_ptr()));
    args.value = att;
    args.flags = typid;
    args.kind = 14;
    args.index = scale;
    Ok(op_e(operations::star_exec, 1, args)?.state.cast())
}
pub fn sort_next_raw(sort: *mut PgNode) -> Result<(u64, *mut PgNode), SiftError> {
    match unsafe { bsort_next_raw_impl(sort.cast())? } {
        Some((raw, _len)) => Ok((1, raw as *mut PgNode)),
        None => Ok((0, ptr::null_mut())),
    }
}
pub fn current_context() -> *mut PgNode {
    snapshot::planner_settings().current_context.cast()
}
pub fn spill_create() -> Result<*mut PgNode, SiftError> {
    unsafe { pg_try_call(|| BufFileCreateTemp(false)) }.map(|p| p.cast::<PgNode>())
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
pub fn finish_tuple_desc(desc: *mut PgNode) -> Result<(), SiftError> {
    inlines::sift_tupdesc_finalize(desc.cast())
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
pub unsafe fn free_expression_context(context: *mut PgNode) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| FreeExprContext(context.cast(), true)) }?;
    Ok(())
}
pub fn tuple_memory(context: *mut PgNode) -> *mut PgNode {
    fd_ptr(context, FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY)
}
pub fn set_scan_tuple(context: *mut PgNode, slot: *mut PgNode) {
    fd_set_ptr(context, FD_EXPRCONTEXT_ECXT_SCANTUPLE, slot);
}
pub fn set_outer_tuple(context: *mut PgNode, slot: *mut PgNode) {
    fd_set_ptr(context, FD_EXPRCONTEXT_ECXT_OUTERTUPLE, slot);
}
/// # Safety
/// The pointers are live objects of the server.
pub unsafe fn values_equal(info: NodeOpt<'_>, collation: u64, left: u64, right: u64) -> Result<bool, SiftError> {
    Ok(unsafe { pg_try_call(|| FunctionCall2Coll(info.as_ptr().cast(), collation as u32, left, right)) }? != 0)
}
pub fn aggregate_item(state: NodeOpt<'_>, index: u64) -> u64 {
    arr_rw(field_pointer(state.as_ptr(), FD_SIFTAGGEXEC_ITEM), 8, index, false, 0)
}
pub fn begin_raw_sort(
    context: *mut PgNode,
    row_bytes: u64,
    compare: *mut PgNode,
    arg: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    crate::plan::node::direct::bsort_begin_raw(context, row_bytes, compare, arg)
}
pub fn begin_tuple_sort(
    context: NodeOpt<'_>,
    desc: NodeOpt<'_>,
    keys: i64,
    atts: NodeOpt<'_>,
    operators: NodeOpt<'_>,
    collations: NodeOpt<'_>,
    nulls_first: NodeOpt<'_>,
) -> Result<*mut PgNode, SiftError> {
    unsafe {
        Ok(bsort_begin_tuple_impl(
            context.as_ptr().cast(),
            desc.as_ptr().cast(),
            (keys & 0xFFFF) as i32,
            atts.as_ptr().cast(),
            operators.as_ptr().cast(),
            collations.as_ptr().cast(),
            nulls_first.as_ptr().cast(),
            (keys >> 16) as u64,
            -1,
            false,
        )?
        .cast())
    }
}
pub fn sort_put_raw(sort: *mut PgNode, key: u64, data: *mut PgNode, bytes: u64) -> Result<(), SiftError> {
    unsafe { bsort_put_raw_impl(sort.cast(), key, data.cast(), bytes as u32) }
}
pub fn sort_finish(sort: *mut PgNode) -> Result<(), SiftError> {
    unsafe { bsort_finish_impl(sort.cast()) }
}
pub fn sort_skip(sort: *mut PgNode, rows: i64) -> Result<(), SiftError> {
    let _ = unsafe { bsort_skip_impl(sort.cast(), rows)? };
    Ok(())
}
pub fn sort_put_slot(sort: NodeOpt<'_>, slot: NodeOpt<'_>) -> Result<(), SiftError> {
    unsafe { bsort_put_slot_impl(sort.as_ptr().cast(), slot.as_ptr().cast()) }
}
pub fn sort_get_slot(sort: *mut PgNode, slot: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(unsafe { bsort_get_slot_impl(sort.cast(), true, slot.cast())? }))
}
pub fn sort_end(sort: NodeOpt<'_>) -> Result<(), SiftError> {
    unsafe { sift_bsort_end(sort.as_ptr().cast()) };
    Ok(())
}
pub fn emit_group(emit: *mut PgNode, arg: *mut PgNode, group: u64, value: u64, count: i64) -> Result<(), SiftError> {
    invoke::void_ptr_u32_u64_i64(emit, arg, group, value, count as u64)?;
    Ok(())
}
pub fn disown(owned: NodeOpt<'_>) {
    fd_set(owned.as_ptr(), FD_SIFTRSOWNED_PTR, 0);
}
