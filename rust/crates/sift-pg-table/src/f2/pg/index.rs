use super::{SiftErrBuf, SiftError, SiftStatus};
use sift_pg_base::pg::server as pg_server;
use sift_pg_base::sys::pg::{Expr, HeapTupleData, MinimalTupleData, TableScanDescData, Var};

#[derive(Debug, Default)]
pub struct SplitNames {
    pub ok: bool,
    pub names: *mut sift_abi::PgList,
}
#[derive(Debug, Default)]
pub struct PackedData {
    pub data: *mut core::ffi::c_char,
    pub length: usize,
}
#[derive(Debug, Default)]
pub struct PackedValue {
    pub data: *mut core::ffi::c_char,
    pub length: usize,
}
#[derive(Debug, Default)]
pub struct DistinctStats {
    pub ok: bool,
    pub distinct: f64,
}

pg_try! {
    drop_slot(in_slot: *mut sift_abi::HostSlot) => pg_server::ExecDropSingleTupleTableSlot(in_slot);
    relation_release(in_relation: *mut sift_abi::HostRel) => sift_pg_base::pg::externs::RelationClose(in_relation);
    numeric_key(in_datum: usize, in_number: i32) -> i64 => sift_pg_col::types::sift_col_numeric_key(in_number, in_datum, 0);
    result_row(in_fc: *mut sift_abi::HostCallInfo, in_values: *mut u64, in_nulls: *mut bool) -> usize => pg_server::sift_result_row(in_fc, in_values, in_nulls) as usize;
    split_names(in_str: *mut core::ffi::c_char) -> SplitNames => {
        let mut names = core::ptr::null_mut();
        let ok = sift_pg_sys::pg::SplitIdentifierString(sift_pg_sys::pg::pstrdup(in_str), b',' as core::ffi::c_char, &mut names);
        SplitNames { ok, names: names.cast() }
    };
    less_operator(in_oid: u32) -> u32 => (*sift_pg_sys::pg::lookup_type_cache(in_oid, sift_pg_sys::pg::TYPECACHE_LT_OPR as i32)).lt_opr;
    quote_name(in_str: *mut core::ffi::c_char) -> *mut core::ffi::c_char => sift_pg_sys::pg::quote_identifier(in_str).cast_mut();
    virtual_sysattr(in_slot: *mut sift_abi::HostSlot, in_nulls: *mut bool, in_number: i32) -> usize => sift_pg_sys::pg::TTSOpsVirtual.getsysattr.map_or(0, |f| f(in_slot.cast(), in_number, in_nulls));
    virtual_materialize(in_slot: *mut sift_abi::HostSlot) => if let Some(f) = sift_pg_sys::pg::TTSOpsVirtual.materialize { f(in_slot.cast()); };
    virtual_copy(in_slot: *mut sift_abi::HostSlot, in_slot2: *mut sift_abi::HostSlot) => if let Some(f) = sift_pg_sys::pg::TTSOpsVirtual.copyslot { f(in_slot.cast(), in_slot2.cast()); };
    virtual_heap(in_slot: *mut sift_abi::HostSlot) -> *mut HeapTupleData => sift_pg_sys::pg::TTSOpsVirtual.copy_heap_tuple.map_or(core::ptr::null_mut(), |f| f(in_slot.cast()));
    virtual_clear(in_slot: *mut sift_abi::HostSlot) => if let Some(f) = sift_pg_sys::pg::TTSOpsVirtual.clear { f(in_slot.cast()); };
    packed_data(in_datum: usize) -> PackedData => {
        let tx = sift_pg_sys::pg::pg_detoast_datum_packed(in_datum as *mut sift_pg_sys::pg::varlena);
        PackedData { data: sift_pg_sys::pg::VARDATA_ANY(tx.cast()).cast_mut(), length: sift_pg_sys::pg::VARSIZE_ANY_EXHDR(tx.cast()) }
    };
    packed_value(in_datum: usize) -> PackedValue => {
        let tx = sift_pg_sys::pg::pg_detoast_datum_packed(in_datum as *mut sift_pg_sys::pg::varlena);
        PackedValue { data: tx.cast(), length: sift_pg_sys::pg::VARSIZE_ANY(tx.cast()) }
    };
    distinct_stats(in_oid: u32, in_int16: i16) -> DistinctStats => {
        let tp = sift_pg_sys::pg::SearchSysCache3(sift_pg_sys::pg::SysCacheIdentifier::STATRELATTINH, in_oid as usize, isize::from(in_int16) as usize, 0);
        if tp.is_null() { DistinctStats { ok: false, distinct: 0.0 } } else {
            let distinct = f64::from((*sift_pg_sys::pg::GETSTRUCT::<sift_pg_sys::pg::FormData_pg_statistic>(tp)).stadistinct);
            sift_pg_sys::pg::ReleaseSysCache(tp);
            DistinctStats { ok: true, distinct }
        }
    };
    serializable() -> bool => sift_pg_sys::pg::XactIsoLevel == sift_pg_sys::pg::XACT_SERIALIZABLE;
}
pg_call!(virtual_minimal(
    in_slot: *mut sift_abi::HostSlot,
    in_number: u32
) -> *mut MinimalTupleData => sift_table_pg_virtual_minimal);
pg_call!(relation_get(in_oid: u32) -> *mut sift_abi::HostRel => sift_table_pg_relation_get);
#[inline]
pub fn chunk_context<T>(chunk: &T) -> sift_pg_base::pg::McxtRef<'_> {
    unsafe { &*sift_pg_base::pg::externs::sift_r3_host_mcxt_chunk_ctx(core::ptr::from_ref(chunk).cast_mut().cast()) }
}
pg_call!(column_expr(
    in_relation: *mut sift_abi::HostRel,
    in_number: i32
) -> ColumnExpr { variable: *mut Var, expression: *mut Expr } => sift_table_pg_column_expr);
pg_call!(wide_type(in_oid: u32) -> bool => sift_table_pg_wide_type);
pg_call!(finite_key(
    in_datum: usize,
    in_number: i32
) -> FiniteKey { ok: bool, key: i64 } => sift_table_pg_finite_key);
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
