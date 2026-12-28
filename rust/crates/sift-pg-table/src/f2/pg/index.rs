use super::{SiftErrBuf, SiftError, SiftStatus, c_void};
use sift_abi::handles::{Expr, HeapTupleData, MinimalTupleData, TableScanDescData, Var};
sift_pg_base::pg_extern! {
    pub fn sift_table_pg_chunk_context(in_arg: *mut c_void, out_value: *mut *mut sift_abi::HostMemCtx);
}
sift_pg_base::pg_status! {
    #[link_name = "sift_pg_exec_drop_slot"]
    pub fn sift_table_pg_drop_slot(in_slot: *mut sift_abi::HostSlot);
    pub fn sift_table_pg_result_row(in_fc: *mut sift_abi::HostCallInfo, in_values: *mut u64, in_nulls: *mut bool, out_value: *mut usize);
    pub fn sift_table_pg_split_names(in_str: *mut core::ffi::c_char, out_ok: *mut bool, out_names: *mut *mut sift_abi::PgList);
    pub fn sift_table_pg_less_operator(in_oid: u32, out_value: *mut u32);
    pub fn sift_table_pg_quote_name(in_str: *mut core::ffi::c_char, out_value: *mut *mut core::ffi::c_char);
    pub fn sift_table_pg_virtual_sysattr(in_slot: *mut sift_abi::HostSlot, in_nulls: *mut bool, in_number: i32, out_value: *mut usize);
    pub fn sift_table_pg_virtual_materialize(in_slot: *mut sift_abi::HostSlot);
    pub fn sift_table_pg_virtual_copy(in_slot: *mut sift_abi::HostSlot, in_slot2: *mut sift_abi::HostSlot);
    pub fn sift_table_pg_virtual_heap(in_slot: *mut sift_abi::HostSlot, out_value: *mut *mut HeapTupleData);
    pub fn sift_table_pg_virtual_minimal(in_slot: *mut sift_abi::HostSlot, in_number: u32, out_value: *mut *mut MinimalTupleData);
    pub fn sift_table_pg_virtual_clear(in_slot: *mut sift_abi::HostSlot);
    pub fn sift_table_pg_relation_get(in_oid: u32, out_value: *mut *mut sift_abi::HostRel);
    pub fn sift_table_pg_relation_release(in_relation: *mut sift_abi::HostRel);
    pub fn sift_table_pg_column_expr(in_relation: *mut sift_abi::HostRel, in_number: i32, out_variable: *mut *mut Var, out_expression: *mut *mut Expr);
    pub fn sift_table_pg_wide_type(in_oid: u32, out_value: *mut bool);
    pub fn sift_table_pg_numeric_key(in_datum: usize, in_number: i32, out_value: *mut i64);
    pub fn sift_table_pg_packed_data(in_datum: usize, out_data: *mut *mut core::ffi::c_char, out_length: *mut usize);
    pub fn sift_table_pg_packed_value(in_datum: usize, out_data: *mut *mut core::ffi::c_char, out_length: *mut usize);
    pub fn sift_table_pg_finite_key(in_datum: usize, in_number: i32, out_ok: *mut bool, out_key: *mut i64);
    pub fn sift_table_pg_distinct_stats(in_oid: u32, in_int16: i16, out_ok: *mut bool, out_distinct: *mut f64);
    pub fn sift_table_pg_bitmap_next(in_scan: *mut TableScanDescData, offsetnumber: *mut u16, out_ok: *mut bool, out_block: *mut u32, out_lossy: *mut bool, out_recheck: *mut bool, out_count: *mut i32);
}
pg_call!(drop_slot(in_slot: *mut sift_abi::HostSlot) => sift_table_pg_drop_slot);
pg_call!(result_row(
    in_fc: *mut sift_abi::HostCallInfo,
    in_values: *mut u64,
    in_nulls: *mut bool
) -> usize => sift_table_pg_result_row);
pg_call!(split_names(
    in_str: *mut core::ffi::c_char
) -> SplitNames { ok: bool, names: *mut sift_abi::PgList } => sift_table_pg_split_names);
pg_call!(less_operator(in_oid: u32) -> u32 => sift_table_pg_less_operator);
pg_call!(quote_name(in_str: *mut core::ffi::c_char) -> *mut core::ffi::c_char => sift_table_pg_quote_name);
pg_call!(virtual_sysattr(
    in_slot: *mut sift_abi::HostSlot,
    in_nulls: *mut bool,
    in_number: i32
) -> usize => sift_table_pg_virtual_sysattr);
pg_call!(virtual_materialize(in_slot: *mut sift_abi::HostSlot) => sift_table_pg_virtual_materialize);
pg_call!(virtual_copy(in_slot: *mut sift_abi::HostSlot, in_slot2: *mut sift_abi::HostSlot) => sift_table_pg_virtual_copy);
pg_call!(virtual_heap(in_slot: *mut sift_abi::HostSlot) -> *mut HeapTupleData => sift_table_pg_virtual_heap);
pg_call!(virtual_minimal(
    in_slot: *mut sift_abi::HostSlot,
    in_number: u32
) -> *mut MinimalTupleData => sift_table_pg_virtual_minimal);
pg_call!(virtual_clear(in_slot: *mut sift_abi::HostSlot) => sift_table_pg_virtual_clear);
pg_call!(relation_get(in_oid: u32) -> *mut sift_abi::HostRel => sift_table_pg_relation_get);
pg_call!(relation_release(in_relation: *mut sift_abi::HostRel) => sift_table_pg_relation_release);
#[inline]
pub fn chunk_context(in_arg: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut output: *mut c_void = core::ptr::null_mut();
    unsafe { sift_table_pg_chunk_context(in_arg, (&raw mut output).cast()) };
    Ok(output)
}
pg_call!(column_expr(
    in_relation: *mut sift_abi::HostRel,
    in_number: i32
) -> ColumnExpr { variable: *mut Var, expression: *mut Expr } => sift_table_pg_column_expr);
pg_call!(wide_type(in_oid: u32) -> bool => sift_table_pg_wide_type);
pg_call!(numeric_key(in_datum: usize, in_number: i32) -> i64 => sift_table_pg_numeric_key);
pg_call!(packed_data(
    in_datum: usize
) -> PackedData { data: *mut core::ffi::c_char, length: usize } => sift_table_pg_packed_data);
pg_call!(packed_value(
    in_datum: usize
) -> PackedValue { data: *mut core::ffi::c_char, length: usize } => sift_table_pg_packed_value);
pg_call!(finite_key(
    in_datum: usize,
    in_number: i32
) -> FiniteKey { ok: bool, key: i64 } => sift_table_pg_finite_key);
pg_call!(distinct_stats(
    in_oid: u32,
    in_int16: i16
) -> DistinctStats { ok: bool, distinct: f64 } => sift_table_pg_distinct_stats);
pg_call!(bitmap_next(
    in_scan: *mut TableScanDescData,
    offsetnumber: *mut u16
) -> BitmapNext {
    ok: bool,
    block: u32,
    lossy: bool,
    recheck: bool,
    count: i32
} => sift_table_pg_bitmap_next);
