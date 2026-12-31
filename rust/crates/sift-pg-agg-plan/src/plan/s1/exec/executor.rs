use crate::plan::host::client::{arr_rw, fd_ptr, fd_set, fd_set_ptr, field_pointer, struct_size};
use crate::plan::host::exec::leaf::ReScanExprContext;
use crate::plan::host::externs::CreateStandaloneExprContext;
use crate::plan::host::fields::*;
use crate::plan::host::inlines;
pub use crate::plan::host::pg::{
    allocated, append, ast_check_stack, ast_has_vars, ast_var_clause, clear_tuple, context_alloc, context_zero,
    copy_datum, datum_size, delete_context, drop_slot, float8, free, init_expr, list1, list2, own, reset_context,
    single_slot, small_context, store_virtual, template_desc,
};
use crate::plan::host::snapshot;
use crate::plan::host::{invoke, operations, pg};
use crate::plan::node::datum::{datum_numeric_nan_res, native_datum_res, result_put_res, vec_datum_res};
use crate::plan::order::bsort::{
    bsort_begin_tuple_impl, bsort_finish_impl, bsort_put_raw_impl, bsort_put_slot_impl, sift_bsort_end,
};
use crate::plan::order::bsort_cursor::{bsort_get_slot_impl, bsort_next_raw_impl, bsort_skip_impl};
use crate::plan::pb::exports::join::sift_agg_step_open;
use crate::plan::s1::op_e;
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{
    BufFileClose, BufFileCreateTemp, BufFileReadExact, BufFileSeek, BufFileTell, BufFileWrite, FreeExprContext,
    FunctionCall2Coll, TupleDescInitEntry, TupleDescInitEntryCollation, fmgr_info_cxt,
};
use sift_pg_base::pg::pg_try_call;
/// # Safety
/// The pointers are live objects of the server.
pub unsafe fn spill_tell(file: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let (mut segment, mut offset): (c_int, i64) = (0, 0);
    unsafe { pg_try_call(|| BufFileTell(file.cast(), (&raw mut segment).cast(), (&raw mut offset).cast())) }?;
    Ok((segment as u32 as u64, offset as u64))
}
pub fn slot_value(slot: *mut sift_abi::PgNode, att: i64) -> Result<(u64, u64), SiftError> {
    let cell = pg::slot_attr(slot, att)?;
    Ok((cell.value, cell.is_null))
}
pub fn set_slot_value(slot: *mut sift_abi::PgNode, att: u64, value: u64, is_null: bool) -> Result<(), SiftError> {
    let cells = pg::slot_info(slot, 0)?;
    arr_rw(cells.values, 8, att, true, value);
    arr_rw(cells.nulls, 1, att, true, u64::from(is_null));
    Ok(())
}
pub fn set_slot_nulls(slot: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let cells = pg::slot_info(slot, 0)?;
    unsafe { sift_pg_base::guard::opt_slice_mut(cells.nulls.cast::<u8>(), cells.natts as usize).fill(1) };
    Ok(())
}
pub fn expression_context(state: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    if state.is_null() {
        unsafe { pg_try_call(|| CreateStandaloneExprContext()) }.map(|p| p.cast::<sift_abi::PgNode>())
    } else {
        pg::expr_context(field_pointer(state, FD_PLANSTATE_STATE))
    }
}
pub fn evaluate(expr: *mut sift_abi::PgNode, context: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let result = pg::eval_switch(expr, context)?;
    Ok((result.value, result.is_null))
}
pub fn packed_bytes(value: u64) -> Result<(*mut sift_abi::PgNode, u64), SiftError> {
    let packed = pg::packed_bytes(value)?;
    Ok((packed.data, packed.len))
}
pub unsafe fn function_info(context: *mut sift_abi::PgNode, function: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let info = pg::context_zero(context, struct_size(SZ_FMGRINFO))?;
    unsafe { pg_try_call(|| fmgr_info_cxt(function as u32, info.cast(), context.cast())) }?;
    Ok(info)
}
pub fn vector_datum(vector: *mut sift_abi::PgNode, row: u64, typid: u64, scale: u64) -> Result<(u64, u64), SiftError> {
    let (value, is_null) = vec_datum_res(unsafe { &*vector.cast() }, row as u16, typid as u32, scale as i32)?;
    Ok((value, u64::from(is_null)))
}
pub fn native_datum(vector: *mut sift_abi::PgNode, row: u64, typid: u64, scale: u64) -> Result<u64, SiftError> {
    let vec = unsafe { &*vector.cast::<sift_pg_agg_abi::vector::CSiftVec>() };
    Ok(native_datum_res(vec, row as u16, typid as u32, scale as i32)? as u64)
}
pub fn put_result(
    typid: u64,
    vector: *mut sift_abi::PgNode,
    row: u64,
    value: u64,
    expression: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let results = fd_ptr(expression, FD_SIFTAGGPGEXPR_RESULT_CX);
    let context = if results.is_null() { tuple_memory(fd_ptr(expression, FD_SIFTAGGPGEXPR_ECONTEXT)) } else { results };
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(context.cast()) };
    result_put_res(typid as u32, vector.cast(), row as u16, value as usize)
}
pub fn open_step(
    state: *mut sift_abi::PgNode,
    step: *mut sift_abi::PgNode,
    spec: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let mut why: *const sift_abi::PgNode = ptr::null();
    unsafe { sift_agg_step_open(state.cast(), step.cast(), 1, spec.cast(), (&raw mut why).cast()) }?;
    Ok(())
}
pub fn step_runs(
    step: *mut sift_abi::PgNode,
    vector: *mut sift_abi::PgNode,
    selection: *mut sift_abi::PgNode,
    heads: *mut sift_abi::PgNode,
    runs: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let mut args = crate::plan::host::operations::ApStarExec::default().ptrs((step, vector, selection, heads, runs));
    args.kind = 11;
    Ok(op_e(operations::star_exec, 1, args)?.action)
}
pub fn bind_input_column(
    bind: *mut sift_abi::PgNode,
    context: *mut sift_abi::PgNode,
    att: u64,
    typid: u64,
    scale: i64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut args = crate::plan::host::operations::ApStarExec::default().ptrs((bind, context));
    args.value = att;
    args.flags = typid;
    args.kind = 14;
    args.index = scale;
    Ok(op_e(operations::star_exec, 1, args)?.state.cast())
}
pub fn sort_next_raw(sort: *mut sift_abi::PgNode) -> Result<(u64, *mut sift_abi::PgNode), SiftError> {
    match unsafe { bsort_next_raw_impl(sort.cast())? } {
        Some((raw, _len)) => Ok((1, raw as *mut sift_abi::PgNode)),
        None => Ok((0, ptr::null_mut())),
    }
}
pub fn current_context() -> *mut sift_abi::PgNode {
    snapshot::planner_settings().current_context.cast()
}
pub fn spill_create() -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe { pg_try_call(|| BufFileCreateTemp(false)) }.map(|p| p.cast::<sift_abi::PgNode>())
}
pub fn numeric_nan() -> Result<u64, SiftError> {
    Ok(datum_numeric_nan_res()? as u64)
}
/// # Safety
/// The pointers are live objects of the server.
pub unsafe fn spill_close(file: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| BufFileClose(file.cast())) }?;
    Ok(())
}
/// # Safety
/// The pointers are live objects of the server.
pub unsafe fn spill_seek(file: *mut sift_abi::PgNode, segment: u64, offset: u64) -> Result<bool, SiftError> {
    Ok((unsafe { pg_try_call(|| BufFileSeek(file.cast(), segment as i32, offset as i64, 0)) }? as i64 as u64) != 0)
}
/// # Safety
/// The pointers are live objects of the server.
pub unsafe fn spill_write(
    file: *mut sift_abi::PgNode,
    data: *mut sift_abi::PgNode,
    bytes: u64,
) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| BufFileWrite(file.cast(), data.cast(), bytes as usize)) }?;
    Ok(())
}
/// # Safety
/// The pointers are live objects of the server.
pub unsafe fn spill_read(
    file: *mut sift_abi::PgNode,
    data: *mut sift_abi::PgNode,
    bytes: u64,
) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| BufFileReadExact(file.cast(), data.cast(), bytes as usize)) }?;
    Ok(())
}
/// # Safety
/// The pointers are live objects of the server.
pub unsafe fn init_attribute(
    desc: *mut sift_abi::PgNode,
    att: u64,
    name: *mut sift_abi::PgNode,
    typid: u64,
    typmod: i64,
) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| TupleDescInitEntry(desc.cast(), att as i16, name.cast(), typid as u32, typmod as i32, 0))
    }?;
    Ok(())
}
/// # Safety
/// The pointers are live objects of the server.
pub unsafe fn init_attribute_collation(desc: *mut sift_abi::PgNode, att: u64, collation: u64) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| TupleDescInitEntryCollation(desc.cast(), att as i16, collation as u32)) }?;
    Ok(())
}
pub fn finish_tuple_desc(desc: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    inlines::sift_tupdesc_finalize(desc.cast())
}
pub use inlines::reset_expr_context as reset_expression_context;
/// # Safety
/// The pointers are live objects of the server.
pub unsafe fn rescan_expression_context(context: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| ReScanExprContext(context.cast())) }?;
    Ok(())
}
/// # Safety
/// The pointers are live objects of the server.
pub unsafe fn free_expression_context(context: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| FreeExprContext(context.cast(), true)) }?;
    Ok(())
}
pub fn tuple_memory(context: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    fd_ptr(context, FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY)
}
pub fn set_scan_tuple(context: *mut sift_abi::PgNode, slot: *mut sift_abi::PgNode) {
    fd_set_ptr(context, FD_EXPRCONTEXT_ECXT_SCANTUPLE, slot);
}
pub fn set_outer_tuple(context: *mut sift_abi::PgNode, slot: *mut sift_abi::PgNode) {
    fd_set_ptr(context, FD_EXPRCONTEXT_ECXT_OUTERTUPLE, slot);
}
/// # Safety
/// The pointers are live objects of the server.
pub unsafe fn values_equal(
    info: *mut sift_abi::PgNode,
    collation: u64,
    left: u64,
    right: u64,
) -> Result<bool, SiftError> {
    Ok(unsafe { pg_try_call(|| FunctionCall2Coll(info.cast(), collation as u32, left, right)) }? != 0)
}
pub fn aggregate_item(state: *mut sift_abi::PgNode, index: u64) -> u64 {
    arr_rw(field_pointer(state, FD_SIFTAGGEXEC_ITEM), 8, index, false, 0)
}
pub fn begin_raw_sort(
    context: *mut sift_abi::PgNode,
    row_bytes: u64,
    compare: *mut sift_abi::PgNode,
    arg: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    crate::plan::node::direct::bsort_begin_raw(context, row_bytes, compare, arg)
}
pub fn begin_tuple_sort(
    context: *mut sift_abi::PgNode,
    desc: *mut sift_abi::PgNode,
    keys: i64,
    atts: *mut sift_abi::PgNode,
    operators: *mut sift_abi::PgNode,
    collations: *mut sift_abi::PgNode,
    nulls_first: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        Ok(bsort_begin_tuple_impl(
            context.cast(),
            desc.cast(),
            (keys & 0xFFFF) as i32,
            atts.cast(),
            operators.cast(),
            collations.cast(),
            nulls_first.cast(),
            (keys >> 16) as u64,
            -1,
            false,
        )?
        .cast())
    }
}
pub fn sort_put_raw(
    sort: *mut sift_abi::PgNode,
    key: u64,
    data: *mut sift_abi::PgNode,
    bytes: u64,
) -> Result<(), SiftError> {
    unsafe { bsort_put_raw_impl(sort.cast(), key, data.cast(), bytes as u32) }
}
pub fn sort_finish(sort: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe { bsort_finish_impl(sort.cast()) }
}
pub fn sort_skip(sort: *mut sift_abi::PgNode, rows: i64) -> Result<(), SiftError> {
    let _ = unsafe { bsort_skip_impl(sort.cast(), rows)? };
    Ok(())
}
pub fn sort_put_slot(sort: *mut sift_abi::PgNode, slot: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe { bsort_put_slot_impl(sort.cast(), slot.cast()) }
}
pub fn sort_get_slot(sort: *mut sift_abi::PgNode, slot: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(unsafe { bsort_get_slot_impl(sort.cast(), true, slot.cast())? }))
}
pub fn sort_end(sort: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe { sift_bsort_end(sort.cast()) };
    Ok(())
}
pub fn emit_group(
    emit: *mut sift_abi::PgNode,
    arg: *mut sift_abi::PgNode,
    group: u64,
    value: u64,
    count: i64,
) -> Result<(), SiftError> {
    invoke::void_ptr_u32_u64_i64(emit, arg, group, value, count as u64)?;
    Ok(())
}
pub fn disown(owned: *mut sift_abi::PgNode) {
    fd_set(owned, FD_SIFTRSOWNED_PTR, 0);
}
