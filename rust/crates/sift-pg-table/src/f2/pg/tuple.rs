use super::{SiftErrBuf, SiftError, SiftStatus};
use core::ffi::c_char;
use sift_abi::handles::{
    HeapTupleData, HeapTupleHeaderData, MinimalTupleData, SysScanDescData, Varlena,
};
use sift_pg_base::pg::{externs as pg_externs, server as pg_server};

unsafe extern "C" {
    fn heap_copytuple(tuple: *mut HeapTupleData) -> *mut HeapTupleData;
    fn heap_tuple_from_minimal_tuple(mtup: *mut MinimalTupleData) -> *mut HeapTupleData;
    fn detoast_attr(attr: *mut Varlena) -> *mut Varlena;
    fn heap_compute_data_size(
        tuple_desc: *mut sift_abi::PgTupleDesc,
        values: *mut u64,
        isnull: *mut bool,
    ) -> usize;
    fn get_typtype(typid: u32) -> c_char;
    fn CacheInvalidateRelcache(relation: *mut sift_abi::HostRel);
}

pg_try! {
    element_type(in_oid: u32) -> u32 => pg_externs::get_element_type(in_oid);
    init_srf(in_fc: *mut sift_abi::HostCallInfo) => pg_server::InitMaterializedSRF(in_fc, 0);
    copy_tuple(in_tuple: *mut HeapTupleData) -> *mut HeapTupleData => heap_copytuple(in_tuple);
    expand_tuple(minimaltuple: *mut MinimalTupleData) -> *mut HeapTupleData => heap_tuple_from_minimal_tuple(minimaltuple);
    detoast(in_datum: usize) -> usize => detoast_attr(in_datum as *mut Varlena) as usize;
    data_size(in_descriptor: *mut sift_abi::PgTupleDesc, in_values: *mut u64, in_nulls: *mut bool) -> usize => heap_compute_data_size(in_descriptor, in_values, in_nulls);
    is_domain(in_oid: u32) -> bool => get_typtype(in_oid) == b'd' as c_char;
    invalidate_relation(in_relation: *mut sift_abi::HostRel) => CacheInvalidateRelcache(in_relation);
}
sift_pg_base::pg_status! {
    #[link_name = "sift_pg_exec_clear_tuple"]
    pub fn sift_table_pg_clear_slot(in_slot: *mut sift_abi::HostSlot);
    pub fn sift_table_pg_store_virtual(in_slot: *mut sift_abi::HostSlot);
    pub fn sift_table_pg_missing_attr(in_descriptor: *mut sift_abi::PgTupleDesc, in_number: i32, out_datum: *mut usize, out_is_null: *mut bool);
    pub fn sift_table_pg_datum_bytes(in_descriptor: *mut sift_abi::PgTupleDesc, in_datum: usize, in_number: i32, out_data: *mut *mut core::ffi::c_char, out_length: *mut usize);
    pub fn sift_table_pg_fill_tuple(in_descriptor: *mut sift_abi::PgTupleDesc, in_values: *mut u64, in_nulls: *mut bool, heaptupleheader: *mut HeapTupleHeaderData, in_flags: u8, in_size: usize, in_bool: bool);
    pub fn sift_table_pg_base_type(in_oid: u32, out_value: *mut u32);
    pub fn sift_table_pg_paths_scan(in_relation: *mut sift_abi::HostRel, in_snapshot: *mut sift_abi::HostSnap, in_oid: u32, out_value: *mut *mut SysScanDescData);
    pub fn sift_table_pg_paths_next(in_relation: *mut sift_abi::HostRel, sysscandesc: *mut SysScanDescData, out_ok: *mut bool, out_tuple: *mut *mut HeapTupleData, out_name: *mut *mut core::ffi::c_char, out_path: *mut *mut core::ffi::c_char);
    pub fn sift_table_pg_paths_args(in_fc: *mut sift_abi::HostCallInfo, out_relid: *mut u32, out_column: *mut *mut core::ffi::c_char, out_path: *mut *mut core::ffi::c_char);
    pub fn sift_table_pg_paths_check(in_relation: *mut sift_abi::HostRel, in_str: *mut core::ffi::c_char, attrnumber: i16);
    pub fn sift_table_pg_hot_attrs(in_relation: *mut sift_abi::HostRel, out_ok: *mut bool, out_attrs: *mut *mut sift_abi::PgBitmapset);
    pub fn sift_table_pg_attr_equal(in_relation: *mut sift_abi::HostRel, in_tuple: *mut HeapTupleData, minimaltuple: *mut MinimalTupleData, attrnumber: i16, out_value: *mut bool);
    pub fn sift_table_pg_put_values(in_fc: *mut sift_abi::HostCallInfo, in_values: *mut u64, in_nulls: *mut bool);
}
pg_call!(clear_slot(in_slot: *mut sift_abi::HostSlot) => sift_table_pg_clear_slot);
pg_call!(store_virtual(in_slot: *mut sift_abi::HostSlot) => sift_table_pg_store_virtual);
pg_call!(missing_attr(
    in_descriptor: *mut sift_abi::PgTupleDesc,
    in_number: i32
) -> MissingAttr { datum: usize, is_null: bool } => sift_table_pg_missing_attr);
pg_call!(datum_bytes(
    in_descriptor: *mut sift_abi::PgTupleDesc,
    in_datum: usize,
    in_number: i32
) -> DatumBytes { data: *mut core::ffi::c_char, length: usize } => sift_table_pg_datum_bytes);
pg_call!(fill_tuple(
    in_descriptor: *mut sift_abi::PgTupleDesc,
    in_values: *mut u64,
    in_nulls: *mut bool,
    heaptupleheader: *mut HeapTupleHeaderData,
    in_flags: u8,
    in_size: usize,
    in_bool: bool
) => sift_table_pg_fill_tuple);
pg_call!(base_type(in_oid: u32) -> u32 => sift_table_pg_base_type);
pg_call!(paths_scan(
    in_relation: *mut sift_abi::HostRel,
    in_snapshot: *mut sift_abi::HostSnap,
    in_oid: u32
) -> *mut SysScanDescData => sift_table_pg_paths_scan);
pg_call!(paths_next(
    in_relation: *mut sift_abi::HostRel,
    sysscandesc: *mut SysScanDescData
) -> PathsNext {
    ok: bool,
    tuple: *mut HeapTupleData,
    name: *mut core::ffi::c_char,
    path: *mut core::ffi::c_char
} => sift_table_pg_paths_next);
pg_call!(paths_args(
    in_fc: *mut sift_abi::HostCallInfo
) -> PathsArgs { relid: u32, column: *mut core::ffi::c_char, path: *mut core::ffi::c_char } => sift_table_pg_paths_args);
pg_call!(paths_check(
    in_relation: *mut sift_abi::HostRel,
    in_str: *mut core::ffi::c_char,
    attrnumber: i16
) => sift_table_pg_paths_check);
pg_call!(hot_attrs(
    in_relation: *mut sift_abi::HostRel
) -> HotAttrs { ok: bool, attrs: *mut sift_abi::PgBitmapset } => sift_table_pg_hot_attrs);
pg_call!(attr_equal(
    in_relation: *mut sift_abi::HostRel,
    in_tuple: *mut HeapTupleData,
    minimaltuple: *mut MinimalTupleData,
    attrnumber: i16
) -> bool => sift_table_pg_attr_equal);
pg_call!(put_values(
    in_fc: *mut sift_abi::HostCallInfo,
    in_values: *mut u64,
    in_nulls: *mut bool
) => sift_table_pg_put_values);
