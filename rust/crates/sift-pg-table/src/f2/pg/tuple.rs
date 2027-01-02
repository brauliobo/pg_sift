use super::SiftError;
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
    clear_slot(in_slot: *mut sift_abi::HostSlot) => { sift_pg_sys::pg::ExecClearTuple(in_slot.cast()); };
}
#[derive(Debug, Default)]
pub struct BareDatum {
    pub ok: bool,
    pub datum: usize,
}
unsafe extern "C-unwind" {
    fn sift_f2_bare_datum(
        att: *const sift_pg_sys::pg::FormData_pg_attribute,
        bytes: *const core::ffi::c_char,
        len: u32,
        cx: *mut sift_abi::HostMemCtx,
    ) -> usize;
}
pg_try! {
    bare_datum(
        in_attribute: *mut sift_abi::handles::FormDataPgAttribute,
        in_bytes: *const core::ffi::c_char,
        in_length: u32,
        in_context: *mut sift_abi::HostMemCtx,
    ) -> BareDatum => {
        let att = in_attribute.cast::<sift_pg_sys::pg::FormData_pg_attribute>();
        let ok = super::host_exec::attr_bare_bytes(att);
        let datum = if ok { sift_f2_bare_datum(att, in_bytes, in_length, in_context) } else { 0 };
        BareDatum { ok, datum }
    };
}
#[derive(Debug, Default)]
pub struct PathsNext {
    pub ok: bool,
    pub tuple: *mut HeapTupleData,
    pub name: *mut core::ffi::c_char,
    pub path: *mut core::ffi::c_char,
}
#[derive(Debug, Default)]
pub struct PathsArgs {
    pub relid: u32,
    pub column: *mut core::ffi::c_char,
    pub path: *mut core::ffi::c_char,
}
#[derive(Debug, Default)]
pub struct HotAttrs {
    pub ok: bool,
    pub attrs: *mut sift_abi::PgBitmapset,
}
pg_try! {
    fill_tuple(
        in_descriptor: *mut sift_abi::PgTupleDesc,
        in_values: *mut u64,
        in_nulls: *mut bool,
        heaptupleheader: *mut HeapTupleHeaderData,
        in_flags: u8,
        in_size: usize,
        in_bool: bool,
    ) => {
        let d = in_descriptor.cast::<sift_pg_sys::pg::TupleDescData>();
        (*heaptupleheader).t_infomask2 = ((*heaptupleheader).t_infomask2 & !0x07FF) | (((*d).natts as u16) & 0x07FF);
        (*heaptupleheader).t_hoff = in_flags;
        let hoff = usize::from(in_flags);
        let (hdr, data) =
            sift_pg_base::guard::opt_slice_mut(heaptupleheader.cast::<u8>(), hoff + in_size).split_at_mut(hoff);
        let (pre, bits_bytes) = hdr.split_at_mut(core::mem::offset_of!(HeapTupleHeaderData, t_bits));
        let infomask = pre[core::mem::offset_of!(HeapTupleHeaderData, t_infomask)..].as_mut_ptr().cast::<u16>();
        sift_pg_sys::pg::heap_fill_tuple(
            d,
            in_values.cast(),
            in_nulls,
            data.as_mut_ptr().cast(),
            in_size,
            infomask,
            if in_bool { bits_bytes.as_mut_ptr() } else { core::ptr::null_mut() },
        );
    };
    paths_scan(
        in_relation: *mut sift_abi::HostRel,
        in_snapshot: *mut sift_abi::HostSnap,
        in_oid: u32,
    ) -> *mut SysScanDescData => {
        let mut key = core::mem::MaybeUninit::<sift_pg_sys::pg::ScanKeyData>::zeroed();
        sift_pg_sys::pg::ScanKeyInit(
            key.as_mut_ptr(),
            1,
            sift_pg_sys::pg::BTEqualStrategyNumber as u16,
            sift_pg_sys::pg::F_OIDEQ,
            in_oid as usize,
        );
        sift_pg_sys::pg::systable_beginscan(in_relation.cast(), 0, false, in_snapshot.cast(), 1, key.as_mut_ptr())
    };
    paths_next(
        in_relation: *mut sift_abi::HostRel,
        sysscandesc: *mut SysScanDescData,
    ) -> PathsNext => {
        let tup = sift_pg_sys::pg::systable_getnext(sysscandesc);
        if tup.is_null() {
            PathsNext::default()
        } else {
            let d = (*in_relation.cast::<sift_pg_sys::pg::RelationData>()).rd_att;
            let mut nl = false;
            let name = sift_pg_sys::pg::heap_getattr(tup, 2, d, &mut nl) as *mut core::ffi::c_char;
            let raw_path = sift_pg_sys::pg::heap_getattr(tup, 3, d, &mut nl);
            let path = sift_pg_sys::pg::text_to_cstring(sift_pg_sys::pg::pg_detoast_datum_packed(
                raw_path as *mut sift_pg_sys::pg::varlena,
            ));
            PathsNext { ok: true, tuple: tup, name, path }
        }
    };
    paths_check(
        in_relation: *mut sift_abi::HostRel,
        in_str: *mut core::ffi::c_char,
        attrnumber: i16,
    ) => {
        let ops = super::catalog::sift_tbl_ops(in_relation);
        if !ops.is_null()
            && let Some(f) = (*ops).paths_check
        {
            f(in_relation, attrnumber, in_str);
        }
    };
    hot_attrs(in_relation: *mut sift_abi::HostRel) -> HotAttrs => {
        let attrs = sift_pg_sys::pg::RelationGetIndexAttrBitmap(
            in_relation.cast(),
            sift_pg_sys::pg::IndexAttrBitmapKind(3),
        );
        let sum = sift_pg_sys::pg::RelationGetIndexAttrBitmap(
            in_relation.cast(),
            sift_pg_sys::pg::IndexAttrBitmapKind(4),
        );
        HotAttrs { ok: !attrs.is_null() && sum.is_null(), attrs: attrs.cast() }
    };
    attr_equal(
        in_relation: *mut sift_abi::HostRel,
        in_tuple: *mut HeapTupleData,
        minimaltuple: *mut MinimalTupleData,
        attrnumber: i16,
    ) -> bool => {
        let desc = (*in_relation.cast::<sift_pg_sys::pg::RelationData>()).rd_att;
        let mut nw = HeapTupleData {
            t_len: (*minimaltuple).t_len + sift_pg_sys::pg::MINIMAL_TUPLE_OFFSET as u32,
            t_self: sift_pg_sys::pg::ItemPointerData {
                ip_blkid: sift_pg_sys::pg::BlockIdData { bi_hi: 0, bi_lo: 0 },
                ip_posid: 0,
            },
            t_tableOid: 0,
            t_data: minimaltuple.cast::<u8>().sub(sift_pg_sys::pg::MINIMAL_TUPLE_OFFSET as usize).cast(),
        };
        let (mut on, mut nn) = (false, false);
        let att = sift_pg_sys::pg::TupleDescAttr(desc, (attrnumber - 1) as usize);
        let ov = sift_pg_sys::pg::heap_getattr(in_tuple, i32::from(attrnumber), desc, &mut on);
        let fv = sift_pg_sys::pg::heap_getattr(&raw mut nw, i32::from(attrnumber), desc, &mut nn);
        on == nn && (on || sift_pg_sys::pg::datumIsEqual(ov, fv, (*att).attbyval, i32::from((*att).attlen)))
    };
}
#[inline]
pub fn paths_args(in_fc: *mut sift_abi::HostCallInfo) -> Result<PathsArgs, SiftError> {
    let fc = in_fc.cast::<sift_pg_sys::pg::FunctionCallInfoBaseData>();
    let args = unsafe { sift_pg_base::guard::opt_slice((*fc).args.as_ptr(), 3) };
    let (Some(a0), Some(a1), Some(a2)) = (args.first(), args.get(1), args.get(2)) else {
        return Err(SiftError::invalid("sift.table_paths_check: missing arguments"));
    };
    if a0.isnull {
        return Err(SiftError::invalid("sift.table_paths_check: argument \"tbl\" must not be NULL"));
    }
    if a1.isnull {
        return Err(SiftError::invalid("sift.table_paths_check: argument \"col\" must not be NULL"));
    }
    let relid = a0.value as u32;
    let column = a1.value as *mut core::ffi::c_char;
    let path = if a2.isnull {
        core::ptr::null_mut()
    } else {
        sift_pg_base::pg::pg_try_call(|| unsafe {
            sift_pg_sys::pg::text_to_cstring(sift_pg_sys::pg::pg_detoast_datum_packed(
                a2.value as *mut sift_pg_sys::pg::varlena,
            ))
        })?
    };
    Ok(PathsArgs { relid, column, path })
}
