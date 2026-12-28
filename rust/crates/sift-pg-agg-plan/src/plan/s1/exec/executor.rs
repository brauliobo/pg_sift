use crate::plan::host::client::{
    SiftApArgs, arr_rw, fd_ptr, fd_set, fd_set_ptr, field_pointer, struct_size,
};
use crate::plan::host::exec::leaf::{
    CreateTupleDescCopy, ExecBuildProjectionInfo, ExecTypeFromTL, ReScanExprContext,
};
use crate::plan::host::externs::CreateStandaloneExprContext;
use crate::plan::host::fields::*;
use crate::plan::host::inlines;
pub use crate::plan::host::pg::{
    allocated, append, ast_check_stack, ast_has_vars, ast_var_clause, clear_tuple, context_alloc,
    context_zero, copy_datum, datum_size, delete_context, drop_slot, float8, free, init_expr,
    list1, list2, own, reset_context, single_slot, small_context, store_virtual, switch,
    template_desc,
};
use crate::plan::host::snapshot;
use crate::plan::host::{invoke, operations, pg};
use crate::plan::node::datum::{
    datum_numeric_nan_res, native_datum_res, result_put_res, vec_datum_res,
};
use crate::plan::order::bsort::sift_bsort_end;
use crate::plan::order::bsort_cursor::{
    sift_bsort_begin_raw, sift_bsort_begin_tuple, sift_bsort_finish, sift_bsort_get_slot,
    sift_bsort_next_raw, sift_bsort_put_raw, sift_bsort_put_slot, sift_bsort_skip,
};
use crate::plan::pb::exports::join::sift_agg_step_open;
use crate::plan::s1::op_e;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{
    BufFileClose, BufFileCreateTemp, BufFileReadExact, BufFileSeek, BufFileTell, BufFileWrite,
    FreeExprContext, FunctionCall2Coll, TupleDescInitEntry, TupleDescInitEntryCollation,
    fmgr_info_cxt,
};
pub fn current_context() -> *mut c_void {
    snapshot::planner_settings().current_context
}
pub fn spill_create() -> Result<*mut c_void, SiftError> {
    invoke::ptr_bool(BufFileCreateTemp as *mut c_void, 0)
}
pub fn spill_close(file: *mut c_void) -> Result<(), SiftError> {
    invoke::void_ptr(BufFileClose as *mut c_void, file)?;
    Ok(())
}
pub fn spill_tell(file: *mut c_void) -> Result<(u64, u64), SiftError> {
    let (mut segment, mut offset): (c_int, i64) = (0, 0);
    invoke::void_ptr_ptr_ptr(
        BufFileTell as *mut c_void,
        file,
        (&raw mut segment).cast(),
        (&raw mut offset).cast(),
    )?;
    Ok((segment as u32 as u64, offset as u64))
}
pub fn spill_seek(file: *mut c_void, segment: u64, offset: u64) -> Result<bool, SiftError> {
    Ok(invoke::int_ptr_int_offset_int(BufFileSeek as *mut c_void, file, segment, offset, 0)? != 0)
}
pub fn spill_write(file: *mut c_void, data: *mut c_void, bytes: u64) -> Result<(), SiftError> {
    invoke::void_ptr_ptr_size(BufFileWrite as *mut c_void, file, data, bytes)?;
    Ok(())
}
pub fn spill_read(file: *mut c_void, data: *mut c_void, bytes: u64) -> Result<(), SiftError> {
    invoke::void_ptr_ptr_size(BufFileReadExact as *mut c_void, file, data, bytes)?;
    Ok(())
}
pub fn init_attribute(
    desc: *mut c_void,
    att: u64,
    name: *mut c_void,
    typid: u64,
    typmod: i64,
) -> Result<(), SiftError> {
    invoke::void_ptr_i16_ptr_u32_i32_int(
        TupleDescInitEntry as *mut c_void,
        desc,
        att,
        name,
        typid,
        typmod as u64,
        0,
    )?;
    Ok(())
}
pub fn init_attribute_collation(
    desc: *mut c_void,
    att: u64,
    collation: u64,
) -> Result<(), SiftError> {
    invoke::void_ptr_i16_u32(
        TupleDescInitEntryCollation as *mut c_void,
        desc,
        att,
        collation,
    )?;
    Ok(())
}
pub fn finish_tuple_desc(desc: *mut c_void) -> Result<(), SiftError> {
    inlines::sift_tupdesc_finalize(desc.cast())
}
pub fn copy_tuple_desc(desc: *mut c_void) -> Result<*mut c_void, SiftError> {
    invoke::ptr_ptr(CreateTupleDescCopy as *mut c_void, desc)
}
pub fn tuple_desc_from_targets(targets: *mut c_void) -> Result<*mut c_void, SiftError> {
    invoke::ptr_ptr(ExecTypeFromTL as *mut c_void, targets)
}
pub fn build_projection(
    targets: *mut c_void,
    context: *mut c_void,
    slot: *mut c_void,
    state: *mut c_void,
    input: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    invoke::ptr_ptr_ptr_ptr_ptr_ptr(
        ExecBuildProjectionInfo as *mut c_void,
        targets,
        context,
        slot,
        state,
        fd_ptr(input, FD_TUPLETABLESLOT_TTS_TUPLEDESCRIPTOR),
    )
}
pub fn slot_value(slot: *mut c_void, att: i64) -> Result<(u64, u64), SiftError> {
    let cell = pg::slot_attr(slot, att)?;
    Ok((cell.value, cell.is_null))
}
pub fn set_slot_value(
    slot: *mut c_void,
    att: u64,
    value: u64,
    is_null: bool,
) -> Result<(), SiftError> {
    let cells = pg::slot_info(slot, 0)?;
    arr_rw(cells.values, 8, att, true, value);
    arr_rw(cells.nulls, 1, att, true, u64::from(is_null));
    Ok(())
}
pub fn set_slot_nulls(slot: *mut c_void) -> Result<(), SiftError> {
    let cells = pg::slot_info(slot, 0)?;
    unsafe { ptr::write_bytes(cells.nulls.cast::<u8>(), 1, cells.natts as usize) };
    Ok(())
}
pub fn expression_context(state: *mut c_void) -> Result<*mut c_void, SiftError> {
    if state.is_null() {
        invoke::ptr(CreateStandaloneExprContext as *mut c_void)
    } else {
        pg::expr_context(field_pointer(state, FD_PLANSTATE_STATE))
    }
}
pub fn reset_expression_context(context: *mut c_void) -> Result<(), SiftError> {
    inlines::reset_expr_context(context)
}
pub fn rescan_expression_context(context: *mut c_void) -> Result<(), SiftError> {
    invoke::void_ptr(ReScanExprContext as *mut c_void, context)?;
    Ok(())
}
pub fn free_expression_context(context: *mut c_void) -> Result<(), SiftError> {
    invoke::void_ptr_bool(FreeExprContext as *mut c_void, context, 1)?;
    Ok(())
}
pub fn tuple_memory(context: *mut c_void) -> *mut c_void {
    fd_ptr(context, FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY)
}
pub fn set_scan_tuple(context: *mut c_void, slot: *mut c_void) {
    fd_set_ptr(context, FD_EXPRCONTEXT_ECXT_SCANTUPLE, slot);
}
pub fn set_outer_tuple(context: *mut c_void, slot: *mut c_void) {
    fd_set_ptr(context, FD_EXPRCONTEXT_ECXT_OUTERTUPLE, slot);
}
pub fn evaluate(expr: *mut c_void, context: *mut c_void) -> Result<(u64, u64), SiftError> {
    let result = pg::eval_switch(expr, context)?;
    Ok((result.value, result.is_null))
}
pub fn packed_bytes(value: u64) -> Result<(*mut c_void, u64), SiftError> {
    let packed = pg::packed_bytes(value)?;
    Ok((packed.data, packed.len))
}
pub fn function_info(context: *mut c_void, function: u64) -> Result<*mut c_void, SiftError> {
    let info = pg::context_zero(context, struct_size(SZ_FMGRINFO))?;
    invoke::void_u32_ptr_ptr(fmgr_info_cxt as *mut c_void, function, info, context)?;
    Ok(info)
}
pub fn values_equal(
    info: *mut c_void,
    collation: u64,
    left: u64,
    right: u64,
) -> Result<bool, SiftError> {
    Ok(invoke::u64_ptr_u32_u64_u64(
        FunctionCall2Coll as *mut c_void,
        info,
        collation,
        left,
        right,
    )? != 0)
}
pub fn vector_datum(
    vector: *mut c_void,
    row: u64,
    typid: u64,
    scale: u64,
) -> Result<(u64, u64), SiftError> {
    let (value, is_null) = vec_datum_res(
        unsafe { &*vector.cast() },
        row as u16,
        typid as u32,
        scale as i32,
    )?;
    Ok((value, u64::from(is_null)))
}
pub fn native_datum(
    vector: *mut c_void,
    row: u64,
    typid: u64,
    scale: u64,
) -> Result<u64, SiftError> {
    let vec = unsafe { &*vector.cast::<sift_pg_agg_abi::vector::CSiftVec>() };
    Ok(native_datum_res(vec, row as u16, typid as u32, scale as i32)? as u64)
}
pub fn numeric_nan() -> Result<u64, SiftError> {
    Ok(datum_numeric_nan_res()? as u64)
}
pub fn put_result(
    typid: u64,
    vector: *mut c_void,
    row: u64,
    value: u64,
    expression: *mut c_void,
) -> Result<(), SiftError> {
    let oid = typid as u32;
    if matches!(
        oid,
        INT2OID
            | INT4OID
            | DATEOID
            | BOOLOID
            | INT8OID
            | TIMESTAMPOID
            | TIMESTAMPTZOID
            | FLOAT4OID
            | FLOAT8OID
    ) {
        return result_put_res(oid, vector, row as u16, value as usize);
    }
    let results = fd_ptr(expression, FD_SIFTAGGPGEXPR_RESULT_CX);
    let context = if results.is_null() {
        tuple_memory(fd_ptr(expression, FD_SIFTAGGPGEXPR_ECONTEXT))
    } else {
        results
    };
    let old = pg::switch(context);
    let res = result_put_res(oid, vector, row as u16, value as usize);
    let _ = pg::switch(old);
    res
}
pub fn open_step(
    state: *mut c_void,
    step: *mut c_void,
    spec: *mut c_void,
) -> Result<(), SiftError> {
    let mut why: *const c_void = ptr::null();
    invoke::bool_ptr_ptr_u32_ptr_ptr(
        sift_agg_step_open as *mut c_void,
        state,
        step,
        1,
        spec,
        (&raw mut why).cast(),
    )?;
    Ok(())
}
pub fn step_runs(
    step: *mut c_void,
    vector: *mut c_void,
    selection: *mut c_void,
    heads: *mut c_void,
    runs: *mut c_void,
) -> Result<u64, SiftError> {
    let mut args = SiftApArgs::default().ptrs((step, vector, selection, heads, runs));
    args.i[0] = 11;
    Ok(op_e(operations::star_exec, 1, args)?.u[0])
}
pub fn bind_input_column(
    bind: *mut c_void,
    context: *mut c_void,
    att: u64,
    typid: u64,
    scale: i64,
) -> Result<*mut c_void, SiftError> {
    let mut args = SiftApArgs::default().ptrs((bind, context));
    args.u[1] = att;
    args.u[2] = typid;
    args.i[0] = 14;
    args.i[1] = scale;
    Ok(op_e(operations::star_exec, 1, args)?.p[0])
}
pub fn aggregate_item(state: *mut c_void, index: u64) -> u64 {
    arr_rw(
        field_pointer(state, FD_SIFTAGGEXEC_ITEM),
        8,
        index,
        false,
        0,
    )
}
pub fn begin_raw_sort(
    context: *mut c_void,
    row_bytes: u64,
    compare: *mut c_void,
    arg: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    invoke::ptr_ptr_u64_i64_bool_bool_ptr_ptr(
        sift_bsort_begin_raw as *mut c_void,
        context,
        row_bytes,
        (-1i64) as u64,
        0,
        1,
        compare,
        arg,
    )
}
pub fn begin_tuple_sort(
    context: *mut c_void,
    desc: *mut c_void,
    keys: i64,
    atts: *mut c_void,
    operators: *mut c_void,
    collations: *mut c_void,
    nulls_first: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    invoke::ptr_ptr_ptr_int_ptr_ptr_ptr_ptr_u64_i64_bool(
        sift_bsort_begin_tuple as *mut c_void,
        context,
        desc,
        (keys & 0xFFFF) as u64,
        atts,
        operators,
        collations,
        nulls_first,
        (keys >> 16) as u64,
        (-1i64) as u64,
        0,
    )
}
pub fn sort_put_raw(
    sort: *mut c_void,
    key: u64,
    data: *mut c_void,
    bytes: u64,
) -> Result<(), SiftError> {
    invoke::void_ptr_u64_ptr_u32(sift_bsort_put_raw as *mut c_void, sort, key, data, bytes)?;
    Ok(())
}
pub fn sort_finish(sort: *mut c_void) -> Result<(), SiftError> {
    invoke::void_ptr(sift_bsort_finish as *mut c_void, sort)?;
    Ok(())
}
pub fn sort_next_raw(sort: *mut c_void) -> Result<(u64, *mut c_void), SiftError> {
    let mut raw: *const u8 = ptr::null();
    let mut len: u32 = 0;
    let found = invoke::bool_ptr_ptr_ptr(
        sift_bsort_next_raw as *mut c_void,
        sort,
        (&raw mut raw).cast(),
        (&raw mut len).cast(),
    )?;
    Ok((found, raw.cast_mut().cast()))
}
pub fn sort_skip(sort: *mut c_void, rows: i64) -> Result<(), SiftError> {
    invoke::bool_ptr_u64(sift_bsort_skip as *mut c_void, sort, rows as u64)?;
    Ok(())
}
pub fn sort_put_slot(sort: *mut c_void, slot: *mut c_void) -> Result<(), SiftError> {
    invoke::void_ptr_ptr(sift_bsort_put_slot as *mut c_void, sort, slot)?;
    Ok(())
}
pub fn sort_get_slot(sort: *mut c_void, slot: *mut c_void) -> Result<u64, SiftError> {
    invoke::bool_ptr_bool_ptr(sift_bsort_get_slot as *mut c_void, sort, 1, slot)
}
pub fn sort_end(sort: *mut c_void) -> Result<(), SiftError> {
    invoke::void_ptr(sift_bsort_end as *mut c_void, sort)?;
    Ok(())
}
pub fn emit_group(
    emit: *mut c_void,
    arg: *mut c_void,
    group: u64,
    value: u64,
    count: i64,
) -> Result<(), SiftError> {
    invoke::void_ptr_u32_u64_i64(emit, arg, group, value, count as u64)?;
    Ok(())
}
pub fn disown(owned: *mut c_void) {
    fd_set(owned, FD_SIFTRSOWNED_PTR, 0);
}
