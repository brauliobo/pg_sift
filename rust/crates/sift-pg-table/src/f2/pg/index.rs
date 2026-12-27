use super::{SiftErrBuf, SiftError, SiftStatus, c_void};
unsafe extern "C" {
    #[link_name = "sift_pg_exec_drop_slot"]
    pub fn sift_table_pg_drop_slot(in_slot: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_result_row(
        in_fc: *mut sift_abi::HostCallInfo,
        in_values: *mut c_void,
        in_nulls: *mut c_void,
        out_value: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_split_names(
        in_str: *mut c_void,
        out_ok: *mut bool,
        out_names: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_less_operator(
        in_oid: u32,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_quote_name(
        in_str: *mut c_void,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_virtual_sysattr(
        in_slot: *mut c_void,
        in_nulls: *mut c_void,
        in_number: i32,
        out_value: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_virtual_materialize(
        in_slot: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_virtual_copy(
        in_slot: *mut c_void,
        in_slot2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_virtual_heap(
        in_slot: *mut c_void,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_virtual_minimal(
        in_slot: *mut c_void,
        in_number: u32,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_virtual_clear(in_slot: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_relation_get(
        in_oid: u32,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_relation_release(
        in_relation: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_chunk_context(in_arg: *mut c_void, out_value: *mut *mut c_void);
    pub fn sift_table_pg_column_expr(
        in_relation: *mut sift_abi::HostRel,
        in_number: i32,
        out_variable: *mut *mut c_void,
        out_expression: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_wide_type(
        in_oid: u32,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_numeric_key(
        in_datum: usize,
        in_number: i32,
        out_value: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_packed_data(
        in_datum: usize,
        out_data: *mut *mut c_void,
        out_length: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_packed_value(
        in_datum: usize,
        out_data: *mut *mut c_void,
        out_length: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_finite_key(
        in_datum: usize,
        in_number: i32,
        out_ok: *mut bool,
        out_key: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_distinct_stats(
        in_oid: u32,
        in_int16: i16,
        out_ok: *mut bool,
        out_distinct: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_bitmap_next(
        in_scan: *mut c_void,
        offsetnumber: *mut c_void,
        out_ok: *mut bool,
        out_block: *mut u32,
        out_lossy: *mut bool,
        out_recheck: *mut bool,
        out_count: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

}

pg_call!(drop_slot(in_slot: *mut c_void) => sift_table_pg_drop_slot);
pg_call!(result_row(
    in_fc: *mut sift_abi::HostCallInfo,
    in_values: *mut c_void,
    in_nulls: *mut c_void
) -> usize => sift_table_pg_result_row);
pg_call!(split_names(
    in_str: *mut c_void
) -> SplitNames { ok: bool, names: *mut c_void } => sift_table_pg_split_names);
pg_call!(less_operator(in_oid: u32) -> u32 => sift_table_pg_less_operator);
pg_call!(quote_name(in_str: *mut c_void) -> *mut c_void => sift_table_pg_quote_name);
pg_call!(virtual_sysattr(
    in_slot: *mut c_void,
    in_nulls: *mut c_void,
    in_number: i32
) -> usize => sift_table_pg_virtual_sysattr);
pg_call!(virtual_materialize(in_slot: *mut c_void) => sift_table_pg_virtual_materialize);
pg_call!(virtual_copy(in_slot: *mut c_void, in_slot2: *mut c_void) => sift_table_pg_virtual_copy);
pg_call!(virtual_heap(in_slot: *mut c_void) -> *mut c_void => sift_table_pg_virtual_heap);
pg_call!(virtual_minimal(
    in_slot: *mut c_void,
    in_number: u32
) -> *mut c_void => sift_table_pg_virtual_minimal);
pg_call!(virtual_clear(in_slot: *mut c_void) => sift_table_pg_virtual_clear);
pg_call!(relation_get(in_oid: u32) -> *mut c_void => sift_table_pg_relation_get);
pg_call!(relation_release(in_relation: *mut sift_abi::HostRel) => sift_table_pg_relation_release);
#[inline]
pub fn chunk_context(in_arg: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut output: *mut c_void = Default::default();
    unsafe { sift_table_pg_chunk_context(in_arg, &mut output) };
    Ok(output)
}
pg_call!(column_expr(
    in_relation: *mut sift_abi::HostRel,
    in_number: i32
) -> ColumnExpr { variable: *mut c_void, expression: *mut c_void } => sift_table_pg_column_expr);
pg_call!(wide_type(in_oid: u32) -> bool => sift_table_pg_wide_type);
pg_call!(numeric_key(in_datum: usize, in_number: i32) -> i64 => sift_table_pg_numeric_key);
pg_call!(packed_data(
    in_datum: usize
) -> PackedData { data: *mut c_void, length: usize } => sift_table_pg_packed_data);
pg_call!(packed_value(
    in_datum: usize
) -> PackedValue { data: *mut c_void, length: usize } => sift_table_pg_packed_value);
pg_call!(finite_key(
    in_datum: usize,
    in_number: i32
) -> FiniteKey { ok: bool, key: i64 } => sift_table_pg_finite_key);
pg_call!(distinct_stats(
    in_oid: u32,
    in_int16: i16
) -> DistinctStats { ok: bool, distinct: f64 } => sift_table_pg_distinct_stats);
pg_call!(bitmap_next(
    in_scan: *mut c_void,
    offsetnumber: *mut c_void
) -> BitmapNext {
    ok: bool,
    block: u32,
    lossy: bool,
    recheck: bool,
    count: i32
} => sift_table_pg_bitmap_next);
