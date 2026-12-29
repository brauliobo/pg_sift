use super::{SiftErrBuf, SiftError, SiftStatus};
use sift_abi::handles::{HeapTupleData, HeapTupleHeaderData, MinimalTupleData, SysScanDescData};
use sift_pg_base::pg::{externs as pg_externs, pg_try_call, server as pg_server};

#[inline]
pub fn element_type(in_oid: u32) -> Result<u32, SiftError> {
    unsafe { pg_try_call(|| pg_externs::get_element_type(in_oid)) }
}

#[inline]
pub fn init_srf(in_fc: *mut sift_abi::HostCallInfo) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| pg_server::InitMaterializedSRF(in_fc, 0)) }
}
sift_pg_base::pg_status! {
    #[link_name = "sift_pg_exec_clear_tuple"]
    pub fn sift_table_pg_clear_slot(in_slot: *mut sift_abi::HostSlot);
    pub fn sift_table_pg_store_virtual(in_slot: *mut sift_abi::HostSlot);
    pub fn sift_table_pg_copy_tuple(in_tuple: *mut HeapTupleData, out_value: *mut *mut HeapTupleData);
    pub fn sift_table_pg_expand_tuple(minimaltuple: *mut MinimalTupleData, out_value: *mut *mut HeapTupleData);
    pub fn sift_table_pg_missing_attr(in_descriptor: *mut sift_abi::PgTupleDesc, in_number: i32, out_datum: *mut usize, out_is_null: *mut bool);
    pub fn sift_table_pg_detoast(in_datum: usize, out_value: *mut usize);
    pub fn sift_table_pg_datum_bytes(in_descriptor: *mut sift_abi::PgTupleDesc, in_datum: usize, in_number: i32, out_data: *mut *mut core::ffi::c_char, out_length: *mut usize);
    pub fn sift_table_pg_data_size(in_descriptor: *mut sift_abi::PgTupleDesc, in_values: *mut u64, in_nulls: *mut bool, out_value: *mut usize);
    pub fn sift_table_pg_fill_tuple(in_descriptor: *mut sift_abi::PgTupleDesc, in_values: *mut u64, in_nulls: *mut bool, heaptupleheader: *mut HeapTupleHeaderData, in_flags: u8, in_size: usize, in_bool: bool);
    pub fn sift_table_pg_base_type(in_oid: u32, out_value: *mut u32);
    pub fn sift_table_pg_is_domain(in_oid: u32, out_value: *mut bool);
    pub fn sift_table_pg_invalidate_relation(in_relation: *mut sift_abi::HostRel);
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
pg_call!(copy_tuple(in_tuple: *mut HeapTupleData) -> *mut HeapTupleData => sift_table_pg_copy_tuple);
pg_call!(expand_tuple(minimaltuple: *mut MinimalTupleData) -> *mut HeapTupleData => sift_table_pg_expand_tuple);
pg_call!(missing_attr(
    in_descriptor: *mut sift_abi::PgTupleDesc,
    in_number: i32
) -> MissingAttr { datum: usize, is_null: bool } => sift_table_pg_missing_attr);
pg_call!(detoast(in_datum: usize) -> usize => sift_table_pg_detoast);
pg_call!(datum_bytes(
    in_descriptor: *mut sift_abi::PgTupleDesc,
    in_datum: usize,
    in_number: i32
) -> DatumBytes { data: *mut core::ffi::c_char, length: usize } => sift_table_pg_datum_bytes);
pg_call!(data_size(
    in_descriptor: *mut sift_abi::PgTupleDesc,
    in_values: *mut u64,
    in_nulls: *mut bool
) -> usize => sift_table_pg_data_size);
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
pg_call!(is_domain(in_oid: u32) -> bool => sift_table_pg_is_domain);
pg_call!(invalidate_relation(in_relation: *mut sift_abi::HostRel) => sift_table_pg_invalidate_relation);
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
