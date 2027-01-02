use crate::c::sift_host_limit_get;
use crate::f1::consts::CASHOID;
use crate::root::col::abi::{
    PgInterval, SIFT_COL_ARR_NOIMAGE, SIFT_COL_ARRLEN_LANES, SIFT_COL_MAX_LANES, SIFT_COL_SHAPE_INET,
    SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLD_NET, SIFT_COLD_NOIMAGE, SIFT_COLD_SHAPE, SIFT_COLK_SCALAR,
    SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_BOOL, SIFT_COLT_BYTEA, SIFT_COLT_DATE,
    SIFT_COLT_ENUM, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_INT8,
    SIFT_COLT_INTERVAL, SIFT_COLT_JSONB, SIFT_COLT_MACADDR, SIFT_COLT_MACADDR8, SIFT_COLT_MONEY, SIFT_COLT_NUMERIC,
    SIFT_COLT_OTHER, SIFT_COLT_TEXT, SIFT_COLT_TIME, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ, SIFT_COLT_TIMETZ,
    SIFT_COLT_UUID, SIFT_COLT_VARLENA, SIFT_COLTAG_NUMBER, SIFT_COLTAG_UNKNOWN, SiftColDef, SiftColValue,
    def_arrlen_lane, def_is_image,
};
use crate::root::col::shape::{sift_col_shape_of, sift_col_shape_values};
use crate::root::host_alloc_in;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::pg::{BITOID, VARBITOID};
use sift_abi::pg::{
    BOOLOID, BPCHAROID, BYTEAOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INTERVALOID, JSONBOID,
    NAMEOID, NUMERICOID, TEXTOID, TIMEOID, TIMESTAMPOID, TIMESTAMPTZOID, TIMETZOID, UUIDOID, VARCHAROID, VARHDRSZ,
};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_sys::pg::{CIDROID, INETOID, MACADDR8OID, MACADDROID};
use sift_pg_table::host_helpers::host_strdup_bytes;
const SIFT_COL_MAX_SCALE: i64 = 18;
const SIFT_COL_MAX_WIDE_SCALE_LONG: i64 = sift_abi::col::SIFT_COL_MAX_WIDE_SCALE as i64;
const TAG_TYPES: &[(u32, u8)] = &[
    (BOOLOID, SIFT_COLT_BOOL),
    (INT2OID, SIFT_COLT_INT2),
    (INT4OID, SIFT_COLT_INT4),
    (INT8OID, SIFT_COLT_INT8),
    (FLOAT4OID, SIFT_COLT_FLOAT4),
    (FLOAT8OID, SIFT_COLT_FLOAT8),
    (NUMERICOID, SIFT_COLT_NUMERIC),
    (TEXTOID, SIFT_COLT_TEXT),
    (BYTEAOID, SIFT_COLT_BYTEA),
    (DATEOID, SIFT_COLT_DATE),
    (TIMESTAMPOID, SIFT_COLT_TIMESTAMP),
    (TIMESTAMPTZOID, SIFT_COLT_TIMESTAMPTZ),
    (UUIDOID, SIFT_COLT_UUID),
    (JSONBOID, SIFT_COLT_JSONB),
    (CASHOID, SIFT_COLT_MONEY),
    (INTERVALOID, SIFT_COLT_INTERVAL),
    (TIMEOID, SIFT_COLT_TIME),
    (TIMETZOID, SIFT_COLT_TIMETZ),
    (MACADDROID, SIFT_COLT_MACADDR),
    (MACADDR8OID, SIFT_COLT_MACADDR8),
];
const TAG_ALIASES: &[(u32, u8)] = &[
    (VARCHAROID, SIFT_COLT_TEXT),
    (BPCHAROID, SIFT_COLT_TEXT),
    (NAMEOID, SIFT_COLT_TEXT),
    (INETOID, SIFT_COLT_VARLENA),
    (CIDROID, SIFT_COLT_VARLENA),
    (BITOID, SIFT_COLT_VARLENA),
    (VARBITOID, SIFT_COLT_VARLENA),
];
#[derive(Clone, Copy, PartialEq, Eq)]
enum NumericForm {
    Narrow,
    Wide,
    Image,
}
use crate::col::types::{
    sift_flip7_types_att_info, sift_flip7_types_classify_extra, sift_flip7_types_datum_to_values,
    sift_flip7_types_desc_att_base_oid, sift_flip7_types_desc_att_name, sift_flip7_types_format_type,
    sift_flip7_types_interval_to_lanes, sift_flip7_types_is_array, sift_flip7_types_key_numeric,
    sift_flip7_types_lanes_to_interval, sift_flip7_types_nan_numeric, sift_flip7_types_numeric_datum_detoast,
    sift_flip7_types_numeric_fits, sift_flip7_types_numeric_image, sift_flip7_types_numeric_is_nan,
    sift_flip7_types_numeric_is_special_or_scale, sift_flip7_types_numeric_key_slow,
    sift_flip7_types_numeric_wide_datum, sift_flip7_types_numeric_wide_key, sift_flip7_types_values_to_datum,
    sift_flip7_types_varlena_payload, sift_flip7_types_w128_numeric,
};
fn type_of_tag(tag: u8) -> u32 {
    for &(oid, t) in TAG_TYPES {
        if t == tag {
            return oid;
        }
    }
    0
}
fn numeric_form(typmod: i32) -> (NumericForm, u8) {
    unsafe {
        let tm = typmod.wrapping_sub(VARHDRSZ);
        let prec = (tm >> 16) & 0xFFFF;
        let s = ((tm & 0x7FF) ^ 1024) - 1024;
        let wide_max = sift_host_limit_get(c"wide_digits".as_ptr(), SIFT_COL_MAX_WIDE_SCALE_LONG) as i32;
        let int_max = sift_host_limit_get(c"int_digits".as_ptr(), SIFT_COL_MAX_SCALE) as i32;
        if typmod < VARHDRSZ || s < 0 || s > wide_max || prec > wide_max {
            return (NumericForm::Image, 0);
        }
        let form = if prec <= int_max && s <= int_max { NumericForm::Narrow } else { NumericForm::Wide };
        (form, s as u8)
    }
}
pub fn sift_col_leaf_store(typid: u32) -> Option<c_int> {
    Some(match typid {
        INT2OID | INT4OID | INT8OID | BOOLOID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID | NUMERICOID => {
            SIFT_COLS_INT as i32
        }
        FLOAT4OID => SIFT_COLS_F4 as i32,
        FLOAT8OID => SIFT_COLS_F8 as i32,
        TEXTOID | VARCHAROID => SIFT_COLS_STR as i32,
        _ => return None,
    })
}
pub unsafe extern "C" fn sift_col_int_datum(typid: u32, d: usize, out: *mut i64) -> bool {
    let val = match typid {
        INT2OID => (d as i16) as i64,
        INT4OID => (d as i32) as i64,
        INT8OID => d as i64,
        _ => return false,
    };
    if let Some(op) = unsafe { out.as_mut() } {
        *op = val;
    }
    true
}
pub extern "C" fn sift_col_type_of_oid(typid: u32) -> u8 {
    for &(oid, tag) in TAG_TYPES {
        if oid == typid {
            return tag;
        }
    }
    for &(oid, tag) in TAG_ALIASES {
        if oid == typid {
            return tag;
        }
    }
    unsafe { sift_flip7_types_classify_extra(typid) }
}
pub unsafe extern "C" fn sift_col_def_typid(desc: *const sift_abi::PgTupleDesc, def: *const SiftColDef) -> u32 {
    unsafe {
        let Some(d) = def.as_ref() else {
            return 0;
        };
        if def_arrlen_lane(&*d) {
            return INT4OID;
        }
        if (d.flags & SIFT_COLD_DERIVED) != 0 {
            return type_of_tag(d.col_type);
        }
        let path_empty = d.path_bytes().is_empty();
        if d.attno > 0 && (path_empty || d.lane > 0) {
            return pg_global::result_out(0, |out| {
                *out = sift_flip7_types_desc_att_base_oid(&*desc, d.attno as i32)?;
                Ok(())
            });
        }
        type_of_tag(d.col_type)
    }
}
pub extern "C" fn sift_col_leaf_path(desc: Option<&sift_abi::PgTupleDesc>, def: Option<&SiftColDef>) -> *mut c_char {
    let Some(d) = def else {
        return ptr::null_mut();
    };
    unsafe {
        let src = if let Some(path) = d.path().filter(|p| !p.is_empty()) {
            path.as_ptr()
        } else if let Some(desc) = desc {
            sift_flip7_types_desc_att_name(desc, d.attno as i32).map_or(ptr::null(), CStr::as_ptr)
        } else {
            ptr::null()
        };
        if src.is_null() {
            return ptr::null_mut();
        }
        let bytes = CStr::from_ptr(src).to_bytes();
        host_strdup_bytes(ptr::null_mut(), bytes)
    }
}
pub extern "C" fn sift_col_leaf_type(desc: Option<&sift_abi::PgTupleDesc>, def: Option<&SiftColDef>) -> *mut c_char {
    let desc_ptr = desc.map_or(ptr::null(), ptr::from_ref);
    let def_ptr = def.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        let typid = sift_col_def_typid(desc_ptr, def_ptr);
        let base = pg_global::result_out(ptr::null_mut(), |out| {
            *out = sift_flip7_types_format_type(typid)?;
            Ok(())
        });
        let lane = def.map_or(0, |d| d.lane);
        if lane == 0 || base.is_null() {
            return base;
        }
        let base_str = CStr::from_ptr(base).to_str().unwrap_or("");
        let formatted = format!("{base_str} (lane {lane})");
        host_strdup_bytes(ptr::null_mut(), formatted.as_bytes())
    }
}
pub unsafe extern "C" fn sift_col_numeric_scale(att: *const c_void, scale: *mut u8) -> bool {
    unsafe {
        let att = &*att.cast::<sift_pg_sys::pg::FormData_pg_attribute>();
        let mut typmod = att.atttypmod;
        sift_pg_sys::pg::getBaseTypeAndTypmod(att.atttypid, &mut typmod);
        let (form, s) = numeric_form(typmod);
        if form != NumericForm::Narrow {
            return false;
        }
        if let Some(sp) = scale.as_mut() {
            *sp = s;
        }
        true
    }
}
pub extern "C" fn sift_col_is_array_type(typid: u32) -> bool {
    unsafe { sift_flip7_types_is_array(typid) }
}
fn make_lanes(attname: &str, defs: &mut [SiftColDef], lanes: usize) -> c_int {
    unsafe {
        let head_type = defs[0].col_type;
        let head_scale = defs[0].scale;
        let head_flags = defs[0].flags;
        for (k, d) in defs.iter_mut().take(lanes).enumerate() {
            d.parent = -1;
            d.kind = SIFT_COLK_SCALAR;
            d.col_type = head_type;
            d.scale = head_scale;
            if k > 0 {
                d.flags = head_flags & SIFT_COLD_SHAPE;
                d.store = SIFT_COLS_INT;
            }
            d.lanes = if k == 0 && lanes > 1 { lanes as u8 } else { 0 };
            d.lane = k as u8;
            if k == 0 {
                d.set_path(core::ptr::NonNull::new(c"".as_ptr().cast_mut()));
            } else {
                let p = format!("{attname}#{k}");
                d.set_path(core::ptr::NonNull::new(host_strdup_bytes(ptr::null_mut(), p.as_bytes())));
            }
        }
        lanes as i32
    }
}
pub unsafe fn sift_col_att_leaves(att: *const c_void, defs: *mut SiftColDef, arr: c_int) -> c_int {
    unsafe {
        if att.is_null() || defs.is_null() {
            return 0;
        }
        let (typid, typmod, attname) = sift_flip7_types_att_info(&*att.cast());
        let attname = attname.to_str().unwrap_or("");
        sift_pg_base::zero::zero_slice(defs, SIFT_COL_MAX_LANES);
        let slice = sift_pg_base::guard::opt_slice_mut(defs, SIFT_COL_MAX_LANES);
        slice[0].col_type = sift_col_type_of_oid(typid);
        slice[0].store = SIFT_COLS_INT;
        match typid {
            CASHOID | TIMEOID => {
                return make_lanes(attname, slice, 1);
            }
            INTERVALOID => {
                return make_lanes(attname, slice, 3);
            }
            NUMERICOID => {
                let (form, scale) = numeric_form(typmod);
                slice[0].scale = scale;
                return match form {
                    NumericForm::Narrow => make_lanes(attname, slice, 1),
                    NumericForm::Wide => make_lanes(attname, slice, 2),
                    NumericForm::Image => {
                        slice[0].store = SIFT_COLS_STR;
                        make_lanes(attname, slice, 2)
                    }
                };
            }
            _ => {}
        }
        let store = match typid {
            BPCHAROID | NAMEOID => Some(SIFT_COLS_STR as c_int),
            _ => sift_col_leaf_store(typid),
        };
        if let Some(store) = store {
            slice[0].store = store as u8;
            slice[0].flags = if typid == BPCHAROID && typmod < 0 { SIFT_COLD_LOSSY } else { 0 };
            return make_lanes(attname, slice, 1);
        }
        if slice[0].col_type == SIFT_COLT_ENUM {
            return make_lanes(attname, slice, 1);
        }
        let shape = sift_col_shape_of(typid);
        if shape != 0 {
            slice[0].store = SIFT_COLS_STR;
            slice[0].flags = SIFT_COLD_SHAPE | if shape == SIFT_COL_SHAPE_INET { SIFT_COLD_NET } else { 0 };
            return make_lanes(attname, slice, 3);
        }
        if slice[0].col_type == SIFT_COLT_UUID || slice[0].col_type == SIFT_COLT_BYTEA || def_is_image(&slice[0]) {
            slice[0].store = SIFT_COLS_STR;
            if arr != 0 && sift_col_is_array_type(typid) {
                if arr == SIFT_COL_ARR_NOIMAGE {
                    slice[0].flags = SIFT_COLD_LOSSY | SIFT_COLD_NOIMAGE;
                }
                return make_lanes(attname, slice, SIFT_COL_ARRLEN_LANES);
            }
            return make_lanes(attname, slice, 1);
        }
        slice[0].col_type = SIFT_COLT_OTHER;
        slice[0].store = SIFT_COLS_STR;
        slice[0].flags = SIFT_COLD_LOSSY;
        make_lanes(attname, slice, 1)
    }
}
pub fn sift_col_numeric_key_exact(scale: c_int, value: usize) -> Option<i64> {
    // SAFETY: the payload is read within its length.
    unsafe {
        let Some(bytes) = sift_flip7_types_varlena_payload(&*(value as *const sift_abi::handles::Varlena)) else {
            return None;
        };
        if bytes.len() < 2 {
            return None;
        }
        let hdr = u16::from_ne_bytes([bytes[0], bytes[1]]);
        let (neg, weight, digit_bytes): (bool, i32, &[u8]) = if (hdr & 0xC000) == 0x8000 {
            let neg = (hdr & 0x2000) != 0;
            let w = ((hdr & 0x003F) as i32) - if (hdr & 0x0040) != 0 { 0x0040 } else { 0 };
            (neg, w, &bytes[2..])
        } else {
            if (hdr & 0xC000) == 0xC000 || bytes.len() < 4 {
                return None;
            }
            let neg = (hdr & 0xC000) == 0x4000;
            let w = i16::from_ne_bytes([bytes[2], bytes[3]]) as i32;
            (neg, w, &bytes[4..])
        };
        let nd = digit_bytes.len() / 2;
        if nd > 5 {
            return None;
        }
        let mut d = 0u128;
        for i in 0..nd {
            let digit = i16::from_ne_bytes([digit_bytes[2 * i], digit_bytes[2 * i + 1]]);
            d = d * 10_000 + (digit as u128);
        }
        if d == 0 {
            return Some(0);
        }
        let mut e = 4 * (weight - (nd as i32 - 1)) + scale;
        while e.is_negative() && d.is_multiple_of(10) {
            d /= 10;
            e += 1;
        }
        if !(0..=18).contains(&e) {
            return None;
        }
        for _ in 0..e {
            d *= 10;
        }
        let limit = (i64::MAX as u128) + u128::from(neg);
        if d > limit {
            return None;
        }
        let res = if neg { -((d - 1) as i64) - 1 } else { d as i64 };
        Some(res)
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_numeric_key_fits(scale: c_int, value: usize) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = sift_flip7_types_numeric_fits(scale, value)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_numeric_leaf_key(scale: c_int, value: usize, key: Option<&mut i64>) -> bool {
    let Some(key) = key else { return false };
    unsafe {
        pg_global::result_out(false, |out| {
            if let Some(found) = numeric_leaf_key(scale, value)? {
                *key = found;
                *out = true;
            }
            Ok(())
        })
    }
}
fn numeric_leaf_key(scale: c_int, value: usize) -> Result<Option<i64>, SiftError> {
    const LIM: i64 = 1_000_000_000_000_000_000;
    // SAFETY: the value is a numeric of the leaf.
    unsafe {
        if sift_flip7_types_numeric_is_special_or_scale(value, scale)? {
            return Ok(None);
        }
        if let Some(key) = sift_col_numeric_key_exact(scale, value) {
            return Ok((key > -LIM && key < LIM).then_some(key));
        }
        if !sift_flip7_types_numeric_fits(scale, value)? {
            return Ok(None);
        }
        Ok(Some(sift_flip7_types_numeric_key_slow(scale, value, 0)?))
    }
}
pub extern "C" fn sift_col_key_numeric(scale: c_int, key: i64) -> usize {
    unsafe {
        pg_global::result_out(0, |out| {
            *out = sift_flip7_types_key_numeric(scale, key)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_numeric_wide_key(
    scale: c_int,
    value: usize,
    round: c_int,
    hi: Option<&mut i64>,
    lo: Option<&mut i64>,
) -> c_int {
    let (Some(hi), Some(lo)) = (hi, lo) else { return 0 };
    unsafe {
        pg_global::result_out(0, |out| {
            let (status, lanes) = sift_flip7_types_numeric_wide_key(scale, value, round)?;
            if let Some(pair) = lanes {
                [*hi, *lo] = pair;
            }
            *out = status;
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_w128_numeric(v: i128, scale: c_int) -> usize {
    let hi = (v >> 64) as i64;
    let lo = (v as u64) as i64;
    unsafe {
        pg_global::result_out(0, |out| {
            *out = sift_flip7_types_w128_numeric(hi, lo, scale)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_numeric_image(value: usize, len: Option<&mut u32>, dscale: Option<&mut i32>) -> *mut u8 {
    let (Some(len), Some(dscale)) = (len, dscale) else { return ptr::null_mut() };
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            use sift_pg_base::pg::{McxtOps, McxtRef};
            let (img, scale) = sift_flip7_types_numeric_image(value, McxtRef::from_raw(ptr::null_mut()))?;
            *out = img.as_mut_ptr();
            *len = img.len() as u32;
            *dscale = scale;
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_nan_numeric() -> usize {
    unsafe {
        pg_global::result_out(0, |out| {
            *out = sift_flip7_types_nan_numeric()?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_numeric_exception(xp: *const c_char, xplen: u32) -> usize {
    unsafe {
        if xplen == 0 {
            return sift_col_nan_numeric();
        }
        let dst = (host_alloc_in(ptr::null_mut(), xplen as usize, 8, false)).cast::<u8>();
        if dst.is_null() {
            return 0;
        }
        sift_pg_base::guard::copy_opt(xp.cast::<u8>(), dst, xplen as usize);
        dst as usize
    }
}
pub extern "C" fn sift_col_interval_lanes(
    iv: Option<&PgInterval>,
    hi: Option<&mut i64>,
    lo: Option<&mut i64>,
    md: Option<&mut i64>,
) {
    let (Some(iv), Some(hi), Some(lo), Some(md)) = (iv, hi, lo, md) else {
        return;
    };
    [*hi, *lo, *md] = sift_flip7_types_interval_to_lanes(iv);
}
pub extern "C" fn sift_col_lanes_interval(hi: i64, lo: i64, md: i64) -> *mut PgInterval {
    unsafe {
        let iv = host_alloc_in(ptr::null_mut(), size_of::<PgInterval>(), align_of::<PgInterval>(), false)
            .cast::<PgInterval>();
        if iv.is_null() {
            return ptr::null_mut();
        }
        iv.write(sift_flip7_types_lanes_to_interval([hi, lo, md]));
        iv
    }
}
pub unsafe extern "C" fn sift_col_datum_values_att(
    def: *const SiftColDef,
    attlen: i16,
    attbyval: bool,
    d: usize,
    name: bool,
    v: *mut SiftColValue,
) {
    unsafe {
        if def.is_null() || v.is_null() {
            return;
        }
        let dref = &*def;
        let lanes = (dref.lanes as usize).max(1);
        let vals = sift_pg_base::guard::opt_slice_mut(v, lanes);
        for slot in vals.iter_mut() {
            *slot = SiftColValue::zero();
            slot.tag = SIFT_COLTAG_UNKNOWN;
        }
        if let Some(first) = vals.first_mut() {
            match dref.col_type {
                SIFT_COLT_INT2 => {
                    first.v.i = (d as i16) as i64;
                    return;
                }
                SIFT_COLT_INT4 | SIFT_COLT_DATE => {
                    first.v.i = (d as i32) as i64;
                    return;
                }
                SIFT_COLT_INT8 | SIFT_COLT_TIMESTAMP | SIFT_COLT_TIMESTAMPTZ | SIFT_COLT_MONEY | SIFT_COLT_TIME => {
                    first.v.i = d as i64;
                    return;
                }
                SIFT_COLT_BOOL => {
                    first.v.i = i64::from((d & 0xFF) != 0);
                    return;
                }
                SIFT_COLT_ENUM => {
                    first.v.i = (d as u32 as i32) as i64;
                    return;
                }
                SIFT_COLT_FLOAT4 => {
                    first.v.f = sift_pg_base::pg::float4::wide(f32::from_bits(d as u32));
                    return;
                }
                SIFT_COLT_FLOAT8 => {
                    first.v.f = f64::from_bits(d as u64);
                    return;
                }
                SIFT_COLT_UUID | SIFT_COLT_MACADDR | SIFT_COLT_MACADDR8 | SIFT_COLT_TIMETZ => {
                    first.v.s = d as *const c_char;
                    first.len = match dref.col_type {
                        SIFT_COLT_UUID => 16,
                        SIFT_COLT_MACADDR => 6,
                        SIFT_COLT_MACADDR8 => 8,
                        _ => 12,
                    };
                    return;
                }
                SIFT_COLT_BYTEA | SIFT_COLT_VARLENA | SIFT_COLT_INTERVAL | SIFT_COLT_OTHER | SIFT_COLT_NUMERIC => {}
                _ if name => {
                    let p = d as *const c_char;
                    if p.is_null() {
                        return;
                    }
                    let text = CStr::from_ptr(p);
                    first.v.s = text.as_ptr();
                    first.len = text.to_bytes().len() as u32;
                    return;
                }
                _ => {}
            }
        }
        pg_global::result(|| {
            match dref.col_type {
                SIFT_COLT_NUMERIC => {
                    use sift_pg_base::pg::{McxtOps, McxtRef};
                    let (nd, bytes) =
                        sift_flip7_types_numeric_datum_detoast(&*(d as *const sift_abi::handles::Varlena))?;
                    let stored = if dref.store == SIFT_COLS_STR {
                        let (img, dscale) = sift_flip7_types_numeric_image(nd, McxtRef::from_raw(ptr::null_mut()))?;
                        vals[0].v.s = img.as_ptr().cast();
                        vals[0].len = img.len() as u32;
                        vals[1].v.i = dscale as i64;
                        true
                    } else if lanes == 1 {
                        let key = numeric_leaf_key(dref.scale as i32, nd)?;
                        if let Some(key) = key {
                            vals[0].v.i = key;
                        }
                        key.is_some()
                    } else {
                        let (mut hi, mut lo) = (0i64, 0i64);
                        let fits = sift_flip7_types_numeric_wide_datum(nd, dref.scale as i32, &mut hi, &mut lo)?;
                        if fits {
                            vals[0].v.i = hi;
                            vals[1].v.i = lo;
                        }
                        fits
                    };
                    if !stored {
                        for slot in vals.iter_mut() {
                            slot.isnull = true;
                            slot.overflow = true;
                        }
                        if !sift_flip7_types_numeric_is_nan(nd)?
                            && let Some(first) = vals.first_mut()
                        {
                            first.tag = SIFT_COLTAG_NUMBER;
                            first.xp = bytes.as_ptr().cast();
                            first.xplen = bytes.len() as u32;
                        }
                    }
                }
                _ => {
                    sift_flip7_types_datum_to_values(dref, attlen, attbyval, d, vals)?;
                    if (dref.col_type == SIFT_COLT_BYTEA || dref.col_type == SIFT_COLT_VARLENA) && dref.shape() != 0 {
                        let img_datum = (&*v).v.s as usize;
                        sift_col_shape_values(def.as_ref(), img_datum, v.cast::<[SiftColValue; 3]>().as_mut());
                    }
                }
            }
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_datum_values(def: *const SiftColDef, d: usize, name: bool, v: *mut SiftColValue) {
    unsafe { sift_col_datum_values_att(def, 0, false, d, name, v) };
}
pub unsafe extern "C" fn sift_col_values_datum(
    def: *const SiftColDef,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    v: *const SiftColValue,
    cx: *mut HostMemCtx,
) -> usize {
    use sift_pg_base::pg::McxtOps;
    unsafe {
        let (Some(def), Some(val)) = (def.as_ref(), v.as_ref()) else {
            return 0;
        };
        let lanes = match def.col_type {
            SIFT_COLT_BOOL => return usize::from(val.v.i != 0),
            SIFT_COLT_INT2 => return val.v.i as i16 as usize,
            SIFT_COLT_INT4 | SIFT_COLT_DATE => return val.v.i as i32 as usize,
            SIFT_COLT_FLOAT4 => return sift_pg_base::pg::float4::datum(val.v.f),
            SIFT_COLT_FLOAT8 => return val.v.f.to_bits() as usize,
            SIFT_COLT_INT8 | SIFT_COLT_TIMESTAMP | SIFT_COLT_TIMESTAMPTZ | SIFT_COLT_MONEY | SIFT_COLT_TIME => {
                return val.v.i as usize;
            }
            SIFT_COLT_ENUM => return val.v.i as u32 as usize,
            SIFT_COLT_INTERVAL => 3,
            SIFT_COLT_NUMERIC if !val.isnull && (def.store == SIFT_COLS_STR || def.lanes == 2) => 2,
            _ => 1,
        };
        pg_global::result_out(0, |out| {
            let vals = sift_pg_base::guard::opt_slice(v, lanes);
            *out = sift_flip7_types_values_to_datum(
                def,
                typid,
                typlen,
                typbyval,
                vals,
                sift_pg_base::pg::McxtRef::from_raw(cx),
            )?;
            Ok(())
        })
    }
}
