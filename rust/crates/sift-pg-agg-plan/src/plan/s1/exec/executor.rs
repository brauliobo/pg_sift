use crate::plan::host::client::{arr_rw, fd_ptr, fd_set, fd_set_ptr, field_pointer, struct_size};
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
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{
    BufFileClose, BufFileCreateTemp, BufFileReadExact, BufFileSeek, BufFileTell, BufFileWrite,
    FreeExprContext, FunctionCall2Coll, TupleDescInitEntry, TupleDescInitEntryCollation,
    fmgr_info_cxt,
};
pub fn current_context() -> *mut sift_abi::PgNode {
    snapshot::planner_settings().current_context.cast()
}
pub fn spill_create() -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_bool(BufFileCreateTemp as *mut sift_abi::PgNode, 0)
}
pub fn spill_close(file: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr(BufFileClose as *mut sift_abi::PgNode, file)?;
    Ok(())
}
pub fn spill_tell(file: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let (mut segment, mut offset): (c_int, i64) = (0, 0);
    invoke::void_ptr_ptr_ptr(
        BufFileTell as *mut sift_abi::PgNode,
        file,
        (&raw mut segment).cast(),
        (&raw mut offset).cast(),
    )?;
    Ok((segment as u32 as u64, offset as u64))
}
pub fn spill_seek(
    file: *mut sift_abi::PgNode,
    segment: u64,
    offset: u64,
) -> Result<bool, SiftError> {
    Ok(invoke::int_ptr_int_offset_int(
        BufFileSeek as *mut sift_abi::PgNode,
        file,
        segment,
        offset,
        0,
    )? != 0)
}
pub fn spill_write(
    file: *mut sift_abi::PgNode,
    data: *mut sift_abi::PgNode,
    bytes: u64,
) -> Result<(), SiftError> {
    invoke::void_ptr_ptr_size(BufFileWrite as *mut sift_abi::PgNode, file, data, bytes)?;
    Ok(())
}
pub fn spill_read(
    file: *mut sift_abi::PgNode,
    data: *mut sift_abi::PgNode,
    bytes: u64,
) -> Result<(), SiftError> {
    invoke::void_ptr_ptr_size(BufFileReadExact as *mut sift_abi::PgNode, file, data, bytes)?;
    Ok(())
}
pub fn init_attribute(
    desc: *mut sift_abi::PgNode,
    att: u64,
    name: *mut sift_abi::PgNode,
    typid: u64,
    typmod: i64,
) -> Result<(), SiftError> {
    invoke::void_ptr_i16_ptr_u32_i32_int(
        TupleDescInitEntry as *mut sift_abi::PgNode,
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
    desc: *mut sift_abi::PgNode,
    att: u64,
    collation: u64,
) -> Result<(), SiftError> {
    invoke::void_ptr_i16_u32(
        TupleDescInitEntryCollation as *mut sift_abi::PgNode,
        desc,
        att,
        collation,
    )?;
    Ok(())
}
pub fn finish_tuple_desc(desc: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    inlines::sift_tupdesc_finalize(desc.cast())
}
pub fn copy_tuple_desc(desc: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_ptr(CreateTupleDescCopy as *mut sift_abi::PgNode, desc)
}
pub fn tuple_desc_from_targets(
    targets: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_ptr(ExecTypeFromTL as *mut sift_abi::PgNode, targets)
}
pub fn build_projection(
    targets: *mut sift_abi::PgNode,
    context: *mut sift_abi::PgNode,
    slot: *mut sift_abi::PgNode,
    state: *mut sift_abi::PgNode,
    input: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_ptr_ptr_ptr_ptr_ptr(
        ExecBuildProjectionInfo as *mut sift_abi::PgNode,
        targets,
        context,
        slot,
        state,
        fd_ptr(input, FD_TUPLETABLESLOT_TTS_TUPLEDESCRIPTOR),
    )
}
pub fn slot_value(slot: *mut sift_abi::PgNode, att: i64) -> Result<(u64, u64), SiftError> {
    let cell = pg::slot_attr(slot, att)?;
    Ok((cell.value, cell.is_null))
}
pub fn set_slot_value(
    slot: *mut sift_abi::PgNode,
    att: u64,
    value: u64,
    is_null: bool,
) -> Result<(), SiftError> {
    let cells = pg::slot_info(slot, 0)?;
    arr_rw(cells.values, 8, att, true, value);
    arr_rw(cells.nulls, 1, att, true, u64::from(is_null));
    Ok(())
}
pub fn set_slot_nulls(slot: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let cells = pg::slot_info(slot, 0)?;
    unsafe { ptr::write_bytes(cells.nulls.cast::<u8>(), 1, cells.natts as usize) };
    Ok(())
}
pub fn expression_context(
    state: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if state.is_null() {
        invoke::ptr(CreateStandaloneExprContext as *mut sift_abi::PgNode)
    } else {
        pg::expr_context(field_pointer(state, FD_PLANSTATE_STATE))
    }
}
pub fn reset_expression_context(context: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    inlines::reset_expr_context(context)
}
pub fn rescan_expression_context(context: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr(ReScanExprContext as *mut sift_abi::PgNode, context)?;
    Ok(())
}
pub fn free_expression_context(context: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr_bool(FreeExprContext as *mut sift_abi::PgNode, context, 1)?;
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
pub fn evaluate(
    expr: *mut sift_abi::PgNode,
    context: *mut sift_abi::PgNode,
) -> Result<(u64, u64), SiftError> {
    let result = pg::eval_switch(expr, context)?;
    Ok((result.value, result.is_null))
}
pub fn packed_bytes(value: u64) -> Result<(*mut sift_abi::PgNode, u64), SiftError> {
    let packed = pg::packed_bytes(value)?;
    Ok((packed.data, packed.len))
}
pub fn function_info(
    context: *mut sift_abi::PgNode,
    function: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let info = pg::context_zero(context, struct_size(SZ_FMGRINFO))?;
    invoke::void_u32_ptr_ptr(
        fmgr_info_cxt as *mut sift_abi::PgNode,
        function,
        info,
        context,
    )?;
    Ok(info)
}
pub fn values_equal(
    info: *mut sift_abi::PgNode,
    collation: u64,
    left: u64,
    right: u64,
) -> Result<bool, SiftError> {
    Ok(invoke::u64_ptr_u32_u64_u64(
        FunctionCall2Coll as *mut sift_abi::PgNode,
        info,
        collation,
        left,
        right,
    )? != 0)
}
pub fn vector_datum(
    vector: *mut sift_abi::PgNode,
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
    vector: *mut sift_abi::PgNode,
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
    vector: *mut sift_abi::PgNode,
    row: u64,
    value: u64,
    expression: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let results = fd_ptr(expression, FD_SIFTAGGPGEXPR_RESULT_CX);
    let context = if results.is_null() {
        tuple_memory(fd_ptr(expression, FD_SIFTAGGPGEXPR_ECONTEXT))
    } else {
        results
    };
    let old = pg::switch(context);
    let res = result_put_res(typid as u32, vector.cast(), row as u16, value as usize);
    let _ = pg::switch(old);
    res
}
pub fn open_step(
    state: *mut sift_abi::PgNode,
    step: *mut sift_abi::PgNode,
    spec: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let mut why: *const sift_abi::PgNode = ptr::null();
    unsafe {
        sift_agg_step_open(
            state.cast(),
            step.cast(),
            1,
            spec.cast(),
            (&raw mut why).cast(),
        )
    }?;
    Ok(())
}
pub fn step_runs(
    step: *mut sift_abi::PgNode,
    vector: *mut sift_abi::PgNode,
    selection: *mut sift_abi::PgNode,
    heads: *mut sift_abi::PgNode,
    runs: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let mut args = crate::plan::host::operations::ApStarExec::default()
        .ptrs((step, vector, selection, heads, runs));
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
pub fn aggregate_item(state: *mut sift_abi::PgNode, index: u64) -> u64 {
    arr_rw(
        field_pointer(state, FD_SIFTAGGEXEC_ITEM),
        8,
        index,
        false,
        0,
    )
}
pub fn begin_raw_sort(
    context: *mut sift_abi::PgNode,
    row_bytes: u64,
    compare: *mut sift_abi::PgNode,
    arg: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_ptr_u64_i64_bool_bool_ptr_ptr(
        sift_bsort_begin_raw as *mut sift_abi::PgNode,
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
    context: *mut sift_abi::PgNode,
    desc: *mut sift_abi::PgNode,
    keys: i64,
    atts: *mut sift_abi::PgNode,
    operators: *mut sift_abi::PgNode,
    collations: *mut sift_abi::PgNode,
    nulls_first: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_ptr_ptr_int_ptr_ptr_ptr_ptr_u64_i64_bool(
        sift_bsort_begin_tuple as *mut sift_abi::PgNode,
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
    sort: *mut sift_abi::PgNode,
    key: u64,
    data: *mut sift_abi::PgNode,
    bytes: u64,
) -> Result<(), SiftError> {
    invoke::void_ptr_u64_ptr_u32(
        sift_bsort_put_raw as *mut sift_abi::PgNode,
        sort,
        key,
        data,
        bytes,
    )?;
    Ok(())
}
pub fn sort_finish(sort: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr(sift_bsort_finish as *mut sift_abi::PgNode, sort)?;
    Ok(())
}
pub fn sort_next_raw(
    sort: *mut sift_abi::PgNode,
) -> Result<(u64, *mut sift_abi::PgNode), SiftError> {
    let mut raw: *const u8 = ptr::null();
    let mut len: u32 = 0;
    let found = invoke::bool_ptr_ptr_ptr(
        sift_bsort_next_raw as *mut sift_abi::PgNode,
        sort,
        (&raw mut raw).cast(),
        (&raw mut len).cast(),
    )?;
    Ok((found, raw.cast_mut().cast()))
}
pub fn sort_skip(sort: *mut sift_abi::PgNode, rows: i64) -> Result<(), SiftError> {
    invoke::bool_ptr_u64(sift_bsort_skip as *mut sift_abi::PgNode, sort, rows as u64)?;
    Ok(())
}
pub fn sort_put_slot(
    sort: *mut sift_abi::PgNode,
    slot: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    invoke::void_ptr_ptr(sift_bsort_put_slot as *mut sift_abi::PgNode, sort, slot)?;
    Ok(())
}
pub fn sort_get_slot(
    sort: *mut sift_abi::PgNode,
    slot: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    invoke::bool_ptr_bool_ptr(sift_bsort_get_slot as *mut sift_abi::PgNode, sort, 1, slot)
}
pub fn sort_end(sort: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    invoke::void_ptr(sift_bsort_end as *mut sift_abi::PgNode, sort)?;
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
