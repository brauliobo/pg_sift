use super::{SiftErrBuf, SiftError, SiftStatus};
use core::ffi::c_char;
use sift_abi::handles::Varlena;
use sift_pg_base::pg::{externs as pg_externs, server as pg_server};
use sift_pg_base::sys::pg::{HeapTupleData, HeapTupleHeaderData, MinimalTupleData, SysScanDescData};
use sift_pg_sys::pg::get_typtype;

use sift_pg_sys::pg::{heap_copytuple, heap_tuple_from_minimal_tuple};
unsafe extern "C" {
    fn detoast_attr(attr: *mut Varlena) -> *mut Varlena;
    fn heap_compute_data_size(tuple_desc: *mut sift_abi::PgTupleDesc, values: *mut u64, isnull: *mut bool) -> usize;
}

#[derive(Debug, Default)]
pub struct MissingAttr {
    pub datum: usize,
    pub is_null: bool,
}
#[derive(Debug, Default)]
pub struct DatumBytes {
    pub data: *mut c_char,
    pub length: usize,
}

pg_try! {
    element_type(in_oid: u32) -> u32 => sift_pg_sys::pg::get_element_type(in_oid);
    init_srf(in_fc: *mut sift_abi::HostCallInfo) => pg_server::InitMaterializedSRF(in_fc, 0);
    copy_tuple(in_tuple: *mut HeapTupleData) -> *mut HeapTupleData => heap_copytuple(in_tuple);
    expand_tuple(minimaltuple: *mut MinimalTupleData) -> *mut HeapTupleData => heap_tuple_from_minimal_tuple(minimaltuple);
    detoast(in_datum: usize) -> usize => detoast_attr(in_datum as *mut Varlena) as usize;
    data_size(in_descriptor: *mut sift_abi::PgTupleDesc, in_values: *mut u64, in_nulls: *mut bool) -> usize => heap_compute_data_size(in_descriptor, in_values, in_nulls);
    is_domain(in_oid: u32) -> bool => get_typtype(in_oid) == b'd' as c_char;
    base_type(in_oid: u32) -> u32 => { let mut tm = -1; sift_pg_sys::pg::getBaseTypeAndTypmod(in_oid, &mut tm) };
    invalidate_relation(in_relation: *mut sift_abi::HostRel) => pg_externs::CacheInvalidateRelcache(in_relation);
    store_virtual(in_slot: *mut sift_abi::HostSlot) => { let _ = sift_pg_sys::pg::ExecStoreVirtualTuple(in_slot.cast()); };
    missing_attr(in_descriptor: *mut sift_abi::PgTupleDesc, in_number: i32) -> MissingAttr => {
        let (d, mut is_null) = (in_descriptor.cast::<sift_pg_sys::pg::TupleDescData>(), false);
        let att = sift_pg_sys::pg::TupleDescAttr(d, (in_number - 1) as usize);
        let mut datum = sift_pg_sys::pg::getmissingattr(d, in_number, &mut is_null);
        if !is_null { datum = sift_pg_sys::pg::datumCopy(datum, (*att).attbyval, i32::from((*att).attlen)); }
        MissingAttr { datum, is_null }
    };
    datum_bytes(in_descriptor: *mut sift_abi::PgTupleDesc, in_datum: usize, in_number: i32) -> DatumBytes => {
        let att = sift_pg_sys::pg::TupleDescAttr(in_descriptor.cast(), (in_number - 1) as usize);
        let (d, length) = if (*att).attlen > 0 { (in_datum, (*att).attlen as usize) } else { let p = sift_pg_sys::pg::pg_detoast_datum(in_datum as *mut sift_pg_sys::pg::varlena); (p as usize, sift_pg_sys::pg::VARSIZE(p.cast())) };
        DatumBytes { data: d as *mut c_char, length }
    };
    put_values(in_fc: *mut sift_abi::HostCallInfo, in_values: *mut u64, in_nulls: *mut bool) => {
        let rsi = sift_pg_base::sys::pg_fcinfo_resultinfo(in_fc.cast()).cast::<sift_pg_sys::pg::ReturnSetInfo>();
        pg_server::tuplestore_putvalues((*rsi).setResult, (*rsi).setDesc.cast(), in_values.cast(), in_nulls);
    };
    datum_copy(in_attribute: *mut sift_abi::handles::FormDataPgAttribute, in_datum: usize) -> usize => {
        let att = in_attribute.cast::<sift_pg_sys::pg::FormData_pg_attribute>();
        sift_pg_sys::pg::datumCopy(in_datum, (*att).attbyval, i32::from((*att).attlen))
    };
    rel_attr(in_relation: *mut sift_abi::HostRel, in_number: i32) -> *mut sift_abi::handles::FormDataPgAttribute => sift_pg_sys::pg::TupleDescAttr((*in_relation.cast::<sift_pg_sys::pg::RelationData>()).rd_att, (in_number - 1) as usize).cast();
    slot_attr(in_slot: *mut sift_abi::HostSlot, in_number: i32) -> *mut sift_abi::handles::FormDataPgAttribute => sift_pg_sys::pg::TupleDescAttr((*in_slot.cast::<sift_pg_sys::pg::TupleTableSlot>()).tts_tupleDescriptor, (in_number - 1) as usize).cast();
}
pg_call!(#[link_name = "sift_pg_exec_clear_tuple"] clear_slot(in_slot: *mut sift_abi::HostSlot) => sift_table_pg_clear_slot);
pg_call!(bare_datum(
    in_attribute: *mut sift_abi::handles::FormDataPgAttribute,
    in_bytes: *const core::ffi::c_char,
    in_length: u32,
    in_context: *mut sift_abi::HostMemCtx
) -> BareDatum { ok: bool, datum: usize } => sift_table_pg_bare_datum);
pg_call!(fill_tuple(
    in_descriptor: *mut sift_abi::PgTupleDesc,
    in_values: *mut u64,
    in_nulls: *mut bool,
    heaptupleheader: *mut HeapTupleHeaderData,
    in_flags: u8,
    in_size: usize,
    in_bool: bool
) => sift_table_pg_fill_tuple);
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
