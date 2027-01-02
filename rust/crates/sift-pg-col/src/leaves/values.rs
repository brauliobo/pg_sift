use super::{ErrorBuf, Handle, Status};
use core::ffi::c_int;
use sift_pg_sys::pg;

sift_pg_base::pg_plain_fns! {
    pub sift_cm_dc_dict_set_built(p0: Handle, cb: Handle, p2: Handle) -> () => {
        let d = &mut *p0.cast::<crate::host::types::SiftCDictC>();
        d.built = if cb.is_null() { None } else { Some(*(&raw const cb).cast()) };
        d.built_arg = p2;
    };
    pub sift_cm_jsonb_present_mask(info: u64, col: i64, out: *mut bool) -> () => {
        let tp = pg::SearchSysCache2(pg::SysCacheIdentifier::ATTNUM, pg::ObjectIdGetDatum(info as u32), pg::Int16GetDatum(col as i16));
        *out = tp.is_null() || {
            let hoff = usize::from((*(*tp).t_data).t_hoff);
            let bytes = sift_pg_base::view::slice_i32((*tp).t_data.cast::<u8>(), (hoff + core::mem::size_of::<pg::FormData_pg_attribute>()) as i32);
            !(*bytes[hoff..].as_ptr().cast::<pg::FormData_pg_attribute>()).attnotnull
        };
        if !tp.is_null() { pg::ReleaseSysCache(tp); }
    };
    pub sift_cm_types_att_info(p0: Handle, out_u0: *mut u64, out_i0: *mut i64, out_p1: *mut Handle) -> () => {
        let a = &*p0.cast::<pg::FormData_pg_attribute>();
        let mut tm = a.atttypmod;
        *out_u0 = u64::from(pg::getBaseTypeAndTypmod(a.atttypid, &mut tm));
        *out_i0 = i64::from(tm);
        *out_p1 = a.attname.data.as_ptr().cast_mut().cast();
    };
}

sift_pg_base::pg_try_status_fns! {
    pub sift_cm_dc_rel_exists(spc_oid: u64, rel_number: u64, out: *mut bool) => {
        let spc = if spc_oid as u32 == pg::MyDatabaseTableSpace { 0 } else { spc_oid as u32 };
        *out = pg::RelidByRelfilenumber(spc, rel_number as u32) != 0;
    };
    pub sift_cm_jsonb_shred_row_fill(_b0: bool, u0: u64, out: *mut Handle) => *out = pg::pg_detoast_datum(pg::DatumGetPointer(u0 as usize)).cast();
    pub sift_cm_numeric_scale(p0: Handle, out: *mut i64) => *out = i64::from(pg::DirectFunctionCall1Coll(Some(pg::numeric_scale), 0, pg::PointerGetDatum(p0)) as i32);
    pub sift_cm_types_format_type(typid: u64, out: *mut Handle) => *out = pg::format_type_be(typid as u32).cast();
    pub sift_cm_types_numeric_datum_detoast(u0: u64, out_p0: *mut Handle, out_u1: *mut u64, out_u2: *mut u64) => {
        let n = pg::pg_detoast_datum(pg::DatumGetPointer(u0 as usize));
        (*out_p0, *out_u1, *out_u2) = (n.cast(), pg::VARSIZE(n.cast()) as u64, pg::PointerGetDatum(n) as u64);
    };
    pub sift_cm_types_numeric_image(value: u64, out_p0: *mut Handle) => *out_p0 = pg::DatumGetPointer::<u8>(pg::DirectFunctionCall1Coll(Some(pg::numeric_out), 0, value as usize)).cast();
    pub sift_cm_types_numeric_is_nan(value: u64, out: *mut bool) => *out = pg::numeric_is_nan(pg::pg_detoast_datum(pg::DatumGetPointer(value as usize)).cast());
    pub sift_cm_types_numeric_is_special_or_scale(value: u64, expected_scale: i64, out: *mut bool) => {
        let n = pg::pg_detoast_datum(pg::DatumGetPointer(value as usize)).cast();
        *out = pg::numeric_is_nan(n) || pg::numeric_is_inf(n) || (pg::DirectFunctionCall1Coll(Some(pg::numeric_scale), 0, pg::PointerGetDatum(n)) as c_int) != expected_scale as c_int;
    };
    pub sift_cm_types_w128_numeric(txt: Handle, out: *mut u64) => *out = pg::DirectFunctionCall3Coll(Some(pg::numeric_in), 0, pg::PointerGetDatum(txt), 0, (-1i32) as usize) as u64;
}

sift_pg_base::pg_extern! {
    pub fn sift_cm_col_image_numeric(len: u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_dc_pin_register(mcxt: Handle, ent_id: u64, unpin_cb: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_dc_register(p0: Handle, p1: Handle, p2: Handle, p3: Handle, p4: Handle, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_jsonb_desc_attr_info(typid: u64) -> bool;
    pub fn sift_cm_jsonb_shred_ensure(p1: Handle, p0: Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_recheck_numeric_int8(p0: Handle, out_i0: *mut i64, out_b0: *mut bool);
    pub fn sift_cm_recheck_value_text(p0: Handle, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_shape_decide(p2: Handle, p0: Handle, i1: i64, unary: bool, fn_info: Handle, operand: u64, negate: bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_shape_elem_key(typid: u64, operand: u64, out: *mut i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_shape_fmgr_init(mcxt: Handle, shape: i64, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_shape_inet_info(u0: u64, out_b0: *mut bool, out_i1: *mut i64, out_u1: *mut u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_shape_range_deser(u0: u64, out_b0: *mut bool, out_b1: *mut bool, out_b2: *mut bool, out_b3: *mut bool, out_i3: *mut i64, out_i1: *mut i64, out_i2: *mut i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_shape_range_elem_oid(typid: u64, out: *mut u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_shred_ctx_create(small: bool, parent: Handle, cached: bool, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_types_datum_to_values(p0: &sift_pg_core::abi::SiftColDef, p1: Handle, u0: u64, attlen: i64, attbyval: bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_types_key_numeric(key: i64, scale: i64, out: *mut u64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_types_numeric_fits(value: u64, scale: i64, out: *mut bool, eb: ErrorBuf) -> Status;
    pub fn sift_cm_types_numeric_key_slow(value: u64, i1: i64, round: i64, out: *mut i64, eb: ErrorBuf) -> Status;
    pub fn sift_cm_types_numeric_wide_key(value: u64, i1: i64, round: i64, out: *mut Handle, eb: ErrorBuf) -> Status;
    pub fn sift_cm_types_values_to_datum(p0: *const sift_pg_core::abi::SiftColDef, p1: *const sift_pg_core::sys::root::col::abi::SiftColValue, cx: Handle, typlen: i64, out: *mut u64, eb: ErrorBuf) -> Status;
}
