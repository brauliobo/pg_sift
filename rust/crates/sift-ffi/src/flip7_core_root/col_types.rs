//! PostgreSQL type <-> column leaf type mapping and on-disk numeric decoder replacing `src/col/types.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::pg::BOOLOID;
use sift_abi::pg::BPCHAROID;
use sift_abi::pg::BYTEAOID;
use sift_abi::pg::DATEOID;
use sift_abi::pg::FLOAT4OID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::INTERVALOID;
use sift_abi::pg::JSONBOID;
use sift_abi::pg::NAMEOID;
use sift_abi::pg::NUMERICOID;
use sift_abi::pg::TEXTOID;
use sift_abi::pg::TIMEOID;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::TIMESTAMPTZOID;
use sift_abi::pg::TIMETZOID;
use sift_abi::pg::UUIDOID;
use sift_abi::pg::VARCHAROID;
use sift_abi::pg::VARHDRSZ;

use sift_abi::HostMemCtx;

use crate::c_host::sift_host_limit_get;

use super::col_abi::{
    PgInterval, SIFT_COL_ARR_NOIMAGE, SIFT_COL_ARRLEN_LANES, SIFT_COL_MAX_LANES,
    SIFT_COL_SHAPE_INET, SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLD_NET, SIFT_COLD_NOIMAGE,
    SIFT_COLD_SHAPE, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR,
    SIFT_COLT_BOOL, SIFT_COLT_BYTEA, SIFT_COLT_DATE, SIFT_COLT_ENUM, SIFT_COLT_FLOAT4,
    SIFT_COLT_FLOAT8, SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_INT8, SIFT_COLT_INTERVAL,
    SIFT_COLT_JSONB, SIFT_COLT_MACADDR, SIFT_COLT_MACADDR8, SIFT_COLT_MONEY, SIFT_COLT_NUMERIC,
    SIFT_COLT_OTHER, SIFT_COLT_TEXT, SIFT_COLT_TIME, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
    SIFT_COLT_TIMETZ, SIFT_COLT_UUID, SIFT_COLT_VARLENA, SIFT_COLTAG_NUMBER, SIFT_COLTAG_UNKNOWN,
    SiftColDef, SiftColValue, def_arrlen_head, def_arrlen_lane, def_is_image, def_shape,
};
use super::col_shape::{sift_col_shape_of, sift_col_shape_values};
use super::host_alloc_in;

const CIDROID: u32 = 650;
const MACADDR8OID: u32 = 774;
const CASHOID: u32 = 790;
const MACADDROID: u32 = 829;
const INETOID: u32 = 869;
const BITOID: u32 = 1560;
const VARBITOID: u32 = 1562;
const SIFT_COL_MAX_SCALE: i64 = 18;
const SIFT_COL_MAX_WIDE_SCALE: i64 = 38;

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

unsafe extern "C" {
    fn sift_flip7_types_classify_extra(typid: u32) -> u8;
    fn sift_flip7_types_desc_att_base_oid(desc: *const c_void, attno: c_int) -> u32;
    fn sift_flip7_types_desc_att_name(desc: *const c_void, attno: c_int) -> *const c_char;
    fn sift_flip7_types_format_type(typid: u32) -> *mut c_char;
    fn sift_flip7_types_att_info(
        att: *const c_void,
        base_oid: *mut u32,
        typmod: *mut i32,
    ) -> *const c_char;
    fn sift_flip7_types_is_array(typid: u32) -> bool;
    fn sift_flip7_types_varlena_payload(d: usize, len_out: *mut u32) -> *const u8;
    fn sift_flip7_types_numeric_fits(scale: c_int, value: usize) -> bool;
    fn sift_flip7_types_numeric_is_nan(value: usize) -> bool;
    fn sift_flip7_types_numeric_is_special_or_scale(value: usize, expected_scale: c_int) -> bool;
    fn sift_flip7_types_numeric_key_slow(scale: c_int, value: usize, round: c_int) -> i64;
    fn sift_flip7_types_key_numeric(scale: c_int, key: i64) -> usize;
    fn sift_flip7_types_numeric_wide_key(
        scale: c_int,
        value: usize,
        round: c_int,
        hi: *mut i64,
        lo: *mut i64,
    ) -> c_int;
    fn sift_flip7_types_w128_numeric(hi: i64, lo: i64, scale: c_int) -> usize;
    fn sift_flip7_types_numeric_image(value: usize, len: *mut u32, dscale: *mut i32) -> *mut u8;
    fn sift_flip7_types_nan_numeric() -> usize;
    fn sift_flip7_types_numeric_datum_detoast(
        d: usize,
        out_ptr: *mut *const c_char,
        out_len: *mut u32,
    ) -> usize;
    fn sift_flip7_types_numeric_wide_datum(
        d: usize,
        scale: c_int,
        hi: *mut i64,
        lo: *mut i64,
    ) -> bool;
    fn sift_flip7_types_datum_to_values(
        def: *const SiftColDef,
        attlen: i16,
        attbyval: bool,
        d: usize,
        name: bool,
        v: *mut SiftColValue,
    );
    fn sift_flip7_types_values_to_datum(
        def: *const SiftColDef,
        typid: u32,
        typlen: i16,
        typbyval: bool,
        v: *const SiftColValue,
        cx: *mut HostMemCtx,
    ) -> usize;
    fn sift_flip7_types_interval_to_lanes(
        time: i64,
        day: i32,
        month: i32,
        hi: *mut i64,
        lo: *mut i64,
        md: *mut i64,
    );
    fn sift_flip7_types_lanes_to_interval(
        hi: i64,
        lo: i64,
        md: i64,
        time: *mut i64,
        day: *mut i32,
        month: *mut i32,
    );
}

fn type_of_tag(tag: u8) -> u32 {
    for &(oid, t) in TAG_TYPES {
        if t == tag {
            return oid;
        }
    }
    0
}

fn numeric_form(typmod: i32) -> (NumericForm, u8) {
    let tm = typmod.wrapping_sub(VARHDRSZ);
    let prec = (tm >> 16) & 0xFFFF;
    let s = ((tm & 0x7FF) ^ 1024) - 1024;
    // SAFETY: static C strings passed to `sift_host_limit_get`.
    let wide_max =
        unsafe { sift_host_limit_get(c"wide_digits".as_ptr(), SIFT_COL_MAX_WIDE_SCALE) } as i32;
    // SAFETY: static C strings passed to `sift_host_limit_get`.
    let int_max = unsafe { sift_host_limit_get(c"int_digits".as_ptr(), SIFT_COL_MAX_SCALE) } as i32;
    if typmod < VARHDRSZ || s < 0 || s > wide_max || prec > wide_max {
        return (NumericForm::Image, 0);
    }
    let form = if prec <= int_max && s <= int_max {
        NumericForm::Narrow
    } else {
        NumericForm::Wide
    };
    (form, s as u8)
}

unsafe fn dup_cstr(cx: *mut HostMemCtx, bytes: &[u8]) -> *mut c_char {
    // SAFETY: allocates NUL-terminated copy in `cx`.
    let p = unsafe { host_alloc_in(cx, bytes.len() + 1, 1, false) }.cast::<u8>();
    if p.is_null() {
        return ptr::null_mut();
    }
    if !bytes.is_empty() {
        // SAFETY: `p` has `bytes.len() + 1` bytes.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len()) };
    }
    // SAFETY: writes NUL terminator.
    unsafe { *p.add(bytes.len()) = 0 };
    p.cast::<c_char>()
}

/// Maps a PostgreSQL type OID to its single-lane `SiftColStore` (`src/col/types.c`).
///
/// # Safety
/// `store` must be a valid writable `*mut c_int`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_leaf_store(typid: u32, store: *mut c_int) -> bool {
    let s = match typid {
        INT2OID | INT4OID | INT8OID | BOOLOID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
        | NUMERICOID => SIFT_COLS_INT as c_int,
        FLOAT4OID => SIFT_COLS_F4 as c_int,
        FLOAT8OID => SIFT_COLS_F8 as c_int,
        TEXTOID | VARCHAROID => SIFT_COLS_STR as c_int,
        _ => return false,
    };
    // SAFETY: caller guarantees `store` is valid.
    if let Some(sp) = unsafe { store.as_mut() } {
        *sp = s;
    }
    true
}

/// Extracts an `int64` from an `int2`, `int4`, or `int8` PostgreSQL `Datum`.
///
/// # Safety
/// `out` must be a valid writable `*mut i64`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_int_datum(typid: u32, d: usize, out: *mut i64) -> bool {
    let val = match typid {
        INT2OID => (d as i16) as i64,
        INT4OID => (d as i32) as i64,
        INT8OID => d as i64,
        _ => return false,
    };
    // SAFETY: caller guarantees `out` is valid.
    if let Some(op) = unsafe { out.as_mut() } {
        *op = val;
    }
    true
}

/// Maps PostgreSQL type OID to logical `SiftColType` tag.
#[unsafe(no_mangle)]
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
    // SAFETY: checks enum/array/range/multirange via PG catalog inside `PG_TRY`.
    unsafe { sift_flip7_types_classify_extra(typid) }
}

/// Resolves the PostgreSQL type OID yielded by leaf `def` on `desc`.
///
/// # Safety
/// `desc` and `def` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_def_typid(desc: *const c_void, def: *const SiftColDef) -> u32 {
    // SAFETY: caller guarantees `def` is readable.
    let Some(d) = (unsafe { def.as_ref() }) else {
        return 0;
    };
    if def_arrlen_lane(d) {
        return INT4OID;
    }
    if (d.flags & SIFT_COLD_DERIVED) != 0 {
        return type_of_tag(d.col_type);
    }
    let path_empty = if d.path.is_null() {
        true
    } else {
        // SAFETY: `d.path` is NUL-terminated when non-null.
        unsafe { *d.path == 0 }
    };
    if d.attno > 0 && (path_empty || d.lane > 0) {
        // SAFETY: reads base type of attribute `d.attno` from `desc`.
        return unsafe { sift_flip7_types_desc_att_base_oid(desc, d.attno as c_int) };
    }
    type_of_tag(d.col_type)
}

/// Returns a `CurrentMemoryContext`-allocated display path for leaf `def`.
///
/// # Safety
/// `desc` and `def` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_leaf_path(
    desc: *const c_void,
    def: *const SiftColDef,
) -> *mut c_char {
    // SAFETY: caller guarantees `def` is readable.
    let Some(d) = (unsafe { def.as_ref() }) else {
        return ptr::null_mut();
    };
    // SAFETY: `d.path` is NUL-terminated when non-null.
    let src = if !d.path.is_null() && unsafe { *d.path != 0 } {
        d.path
    } else {
        // SAFETY: reads attribute name from `desc`.
        unsafe { sift_flip7_types_desc_att_name(desc, d.attno as c_int) }
    };
    if src.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `src` is a valid NUL-terminated C string.
    let bytes = unsafe { CStr::from_ptr(src) }.to_bytes();
    // SAFETY: allocates copy in `CurrentMemoryContext`.
    unsafe { dup_cstr(ptr::null_mut(), bytes) }
}

/// Returns a `CurrentMemoryContext`-allocated display type string for leaf `def`.
///
/// # Safety
/// `desc` and `def` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_leaf_type(
    desc: *const c_void,
    def: *const SiftColDef,
) -> *mut c_char {
    // SAFETY: resolves typid via `sift_col_def_typid`.
    let typid = unsafe { sift_col_def_typid(desc, def) };
    // SAFETY: formats type via PG `format_type_be` inside `PG_TRY`.
    let base = unsafe { sift_flip7_types_format_type(typid) };
    // SAFETY: caller guarantees `def` is readable.
    let lane = unsafe { def.as_ref() }.map_or(0, |d| d.lane);
    if lane == 0 || base.is_null() {
        return base;
    }
    // SAFETY: `base` is NUL-terminated.
    let base_str = unsafe { CStr::from_ptr(base) }.to_str().unwrap_or("");
    let formatted = format!("{base_str} (lane {lane})");
    // SAFETY: allocates copy in `CurrentMemoryContext`.
    unsafe { dup_cstr(ptr::null_mut(), formatted.as_bytes()) }
}

/// Returns the base type's typmod for attribute `att`.
///
/// # Safety
/// `att` must be a valid `Form_pg_attribute`.
pub(crate) unsafe fn sift_col_att_typmod(att: *const c_void) -> i32 {
    let mut base_oid = 0u32;
    let mut typmod = -1i32;
    // SAFETY: queries `getBaseTypeAndTypmod` via C helper.
    unsafe { sift_flip7_types_att_info(att, &mut base_oid, &mut typmod) };
    typmod
}

/// Returns true and writes `*scale` when `att` is a narrow `numeric(p<=18, s<=18)`.
///
/// # Safety
/// `att` and `scale` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_numeric_scale(att: *const c_void, scale: *mut u8) -> bool {
    // SAFETY: reads attribute typmod.
    let tm = unsafe { sift_col_att_typmod(att) };
    let (form, s) = numeric_form(tm);
    if form != NumericForm::Narrow {
        return false;
    }
    // SAFETY: caller guarantees `scale` is writable.
    if let Some(sp) = unsafe { scale.as_mut() } {
        *sp = s;
    }
    true
}

/// Returns true iff `typid` is a proper PostgreSQL array type.
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_is_array_type(typid: u32) -> bool {
    // SAFETY: queries `get_element_type` / `get_array_type` via C helper.
    unsafe { sift_flip7_types_is_array(typid) }
}

unsafe fn make_lanes(attname: *const c_char, defs: &mut [SiftColDef], lanes: usize) -> c_int {
    let name_str = if attname.is_null() {
        ""
    } else {
        // SAFETY: `attname` is a valid NUL-terminated C string.
        unsafe { CStr::from_ptr(attname) }.to_str().unwrap_or("")
    };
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
            d.path = c"".as_ptr();
        } else {
            let p = format!("{name_str}#{k}");
            // SAFETY: allocates path string in `CurrentMemoryContext`.
            d.path = unsafe { dup_cstr(ptr::null_mut(), p.as_bytes()) };
        }
    }
    lanes as c_int
}

/// Builds the 1..3 `SiftColDef` leaves for one index attribute `att`.
///
/// # Safety
/// `att` must be a valid `Form_pg_attribute` and `defs` must have room for `SIFT_COL_MAX_LANES`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_att_leaves(
    att: *const c_void,
    defs: *mut SiftColDef,
    arr: c_int,
) -> c_int {
    if att.is_null() || defs.is_null() {
        return 0;
    }
    let mut typid = 0u32;
    let mut typmod = -1i32;
    // SAFETY: reads attribute base type, typmod, and name.
    let attname = unsafe { sift_flip7_types_att_info(att, &mut typid, &mut typmod) };
    // SAFETY: `defs` has `SIFT_COL_MAX_LANES` writable elements.
    unsafe { ptr::write_bytes(defs, 0, SIFT_COL_MAX_LANES) };
    // SAFETY: `defs` is initialized and writable.
    let slice = unsafe { core::slice::from_raw_parts_mut(defs, SIFT_COL_MAX_LANES) };
    slice[0].col_type = sift_col_type_of_oid(typid);
    slice[0].store = SIFT_COLS_INT;

    match typid {
        CASHOID | TIMEOID => {
            // SAFETY: `slice` has room for 1 lane.
            return unsafe { make_lanes(attname, slice, 1) };
        }
        INTERVALOID => {
            // SAFETY: `slice` has room for 3 lanes.
            return unsafe { make_lanes(attname, slice, 3) };
        }
        NUMERICOID => {
            let (form, scale) = numeric_form(typmod);
            slice[0].scale = scale;
            return match form {
                NumericForm::Narrow => {
                    // SAFETY: `slice` has room for 1 lane.
                    unsafe { make_lanes(attname, slice, 1) }
                }
                NumericForm::Wide => {
                    // SAFETY: `slice` has room for 2 lanes.
                    unsafe { make_lanes(attname, slice, 2) }
                }
                NumericForm::Image => {
                    slice[0].store = SIFT_COLS_STR;
                    // SAFETY: `slice` has room for 2 lanes.
                    unsafe { make_lanes(attname, slice, 2) }
                }
            };
        }
        _ => {}
    }

    let mut store: c_int = SIFT_COLS_INT as c_int;
    let has_store = if typid == BPCHAROID || typid == NAMEOID {
        store = SIFT_COLS_STR as c_int;
        true
    } else {
        // SAFETY: writes to local `store`.
        unsafe { sift_col_leaf_store(typid, &mut store) }
    };
    if has_store {
        slice[0].store = store as u8;
        slice[0].flags = if typid == BPCHAROID && typmod < 0 {
            SIFT_COLD_LOSSY
        } else {
            0
        };
        // SAFETY: `slice` has room for 1 lane.
        return unsafe { make_lanes(attname, slice, 1) };
    }
    if slice[0].col_type == SIFT_COLT_ENUM {
        // SAFETY: `slice` has room for 1 lane.
        return unsafe { make_lanes(attname, slice, 1) };
    }
    let shape = sift_col_shape_of(typid);
    if shape != 0 {
        slice[0].store = SIFT_COLS_STR;
        slice[0].flags = SIFT_COLD_SHAPE
            | if shape == SIFT_COL_SHAPE_INET {
                SIFT_COLD_NET
            } else {
                0
            };
        // SAFETY: `slice` has room for 3 lanes.
        return unsafe { make_lanes(attname, slice, 3) };
    }
    if slice[0].col_type == SIFT_COLT_UUID
        || slice[0].col_type == SIFT_COLT_BYTEA
        || def_is_image(&slice[0])
    {
        slice[0].store = SIFT_COLS_STR;
        if arr != 0 && sift_col_is_array_type(typid) {
            if arr == SIFT_COL_ARR_NOIMAGE {
                slice[0].flags = SIFT_COLD_LOSSY | SIFT_COLD_NOIMAGE;
            }
            // SAFETY: `slice` has room for `SIFT_COL_ARRLEN_LANES`.
            return unsafe { make_lanes(attname, slice, SIFT_COL_ARRLEN_LANES) };
        }
        // SAFETY: `slice` has room for 1 lane.
        return unsafe { make_lanes(attname, slice, 1) };
    }
    slice[0].col_type = SIFT_COLT_OTHER;
    slice[0].store = SIFT_COLS_STR;
    slice[0].flags = SIFT_COLD_LOSSY;
    // SAFETY: `slice` has room for 1 lane.
    unsafe { make_lanes(attname, slice, 1) }
}

/// Fast-path decoder for uncompressed on-disk PostgreSQL `numeric` values with <= 5 base-10000 digits.
///
/// # Safety
/// `value` must be a valid `Numeric` datum and `key` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_numeric_key_exact(
    scale: c_int,
    value: usize,
    key: *mut i64,
) -> bool {
    if key.is_null() {
        return false;
    }
    let mut len = 0u32;
    // SAFETY: inspects varlena header without detoasting or longjmping.
    let ptr = unsafe { sift_flip7_types_varlena_payload(value, &mut len) };
    if ptr.is_null() || len < 2 {
        return false;
    }
    // SAFETY: `ptr` points to `len` readable bytes.
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len as usize) };
    let hdr = u16::from_ne_bytes([bytes[0], bytes[1]]);
    let (neg, weight, digit_bytes): (bool, i32, &[u8]) = if (hdr & 0xC000) == 0x8000 {
        let neg = (hdr & 0x2000) != 0;
        let w = ((hdr & 0x003F) as i32) - if (hdr & 0x0040) != 0 { 0x0040 } else { 0 };
        (neg, w, &bytes[2..])
    } else {
        if (hdr & 0xC000) == 0xC000 || bytes.len() < 4 {
            return false;
        }
        let neg = (hdr & 0xC000) == 0x4000;
        let w = i16::from_ne_bytes([bytes[2], bytes[3]]) as i32;
        (neg, w, &bytes[4..])
    };
    let nd = digit_bytes.len() / 2;
    if nd > 5 {
        return false;
    }
    let mut d = 0u128;
    for i in 0..nd {
        let digit = i16::from_ne_bytes([digit_bytes[2 * i], digit_bytes[2 * i + 1]]);
        d = d * 10_000 + (digit as u128);
    }
    if d == 0 {
        // SAFETY: caller guarantees `key` is writable.
        unsafe { *key = 0 };
        return true;
    }
    let mut e = 4 * (weight - (nd as i32 - 1)) + scale;
    while e < 0 && d.is_multiple_of(10) {
        d /= 10;
        e += 1;
    }
    if !(0..=18).contains(&e) {
        return false;
    }
    for _ in 0..e {
        d *= 10;
    }
    let limit = (i64::MAX as u128) + u128::from(neg);
    if d > limit {
        return false;
    }
    let res = if neg { -((d - 1) as i64) - 1 } else { d as i64 };
    // SAFETY: caller guarantees `key` is writable.
    unsafe { *key = res };
    true
}

/// Checks whether a finite numeric scaled by `10^scale` fits strictly within `(-10^18, 10^18)`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_numeric_key_fits(scale: c_int, value: usize) -> bool {
    // SAFETY: calls PG numeric arithmetic inside `PG_TRY`.
    unsafe { sift_flip7_types_numeric_fits(scale, value) }
}

/// Extracts the exact narrow leaf key for `numeric(p<=18, scale)`.
///
/// # Safety
/// `key` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_numeric_leaf_key(
    scale: c_int,
    value: usize,
    key: *mut i64,
) -> bool {
    const LIM: i64 = 1_000_000_000_000_000_000;
    // SAFETY: checks NaN / Inf / scale mismatch inside `PG_TRY`.
    if unsafe { sift_flip7_types_numeric_is_special_or_scale(value, scale) } {
        return false;
    }
    // SAFETY: tries fast-path exact decode.
    if unsafe { sift_col_numeric_key_exact(scale, value, key) } {
        // SAFETY: `key` was just written.
        let v = unsafe { *key };
        return v > -LIM && v < LIM;
    }
    if !sift_col_numeric_key_fits(scale, value) {
        return false;
    }
    // SAFETY: `key` is writable; `sift_col_numeric_key_fits` guaranteed value fits int64.
    unsafe { *key = sift_flip7_types_numeric_key_slow(scale, value, 0) };
    true
}

/// Converts a scaled integer key back to a PostgreSQL `Numeric` datum.
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_key_numeric(scale: c_int, key: i64) -> usize {
    // SAFETY: calls PG `int64_div_fast_to_numeric` inside `PG_TRY`.
    unsafe { sift_flip7_types_key_numeric(scale, key) }
}

/// Scales a numeric into a 2-lane 128-bit integer key `(hi, lo)`.
///
/// # Safety
/// `hi` and `lo` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_numeric_wide_key(
    scale: c_int,
    value: usize,
    round: c_int,
    hi: *mut i64,
    lo: *mut i64,
) -> c_int {
    // SAFETY: calls PG numeric + `sift_col_decimal_to_w128` inside `PG_TRY`.
    unsafe { sift_flip7_types_numeric_wide_key(scale, value, round, hi, lo) }
}

/// Converts a 128-bit scaled integer `(lo_bits, hi_bits)` back to PostgreSQL `Numeric`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_w128_numeric(v: i128, scale: c_int) -> usize {
    let hi = (v >> 64) as i64;
    let lo = (v as u64) as i64;
    // SAFETY: calls PG `int64_div_fast_to_numeric` / `numeric_in` inside `PG_TRY`.
    unsafe { sift_flip7_types_w128_numeric(hi, lo, scale) }
}

/// Encodes a PostgreSQL `Numeric` datum to its canonical sortable image and display scale.
///
/// # Safety
/// `len` and `dscale` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_numeric_image(
    value: usize,
    len: *mut u32,
    dscale: *mut i32,
) -> *mut u8 {
    // SAFETY: calls PG `numeric_out` + `sift_col_numimg_from_text` inside `PG_TRY`.
    unsafe { sift_flip7_types_numeric_image(value, len, dscale) }
}

/// Returns PostgreSQL's `NaN` numeric datum.
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_nan_numeric() -> usize {
    // SAFETY: calls PG `numeric_in("NaN")` inside `PG_TRY`.
    unsafe { sift_flip7_types_nan_numeric() }
}

/// Restores a numeric exception datum from stored payload bytes (or `NaN` when `xplen == 0`).
///
/// # Safety
/// When `xplen > 0`, `xp` must hold `xplen` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_numeric_exception(xp: *const c_char, xplen: u32) -> usize {
    if xplen == 0 {
        return sift_col_nan_numeric();
    }
    // SAFETY: allocates `xplen` bytes in `CurrentMemoryContext`.
    let dst = unsafe { host_alloc_in(ptr::null_mut(), xplen as usize, 8, false) }.cast::<u8>();
    if dst.is_null() {
        return 0;
    }
    // SAFETY: `xp` holds `xplen` bytes and `dst` is freshly allocated.
    unsafe { ptr::copy_nonoverlapping(xp.cast::<u8>(), dst, xplen as usize) };
    dst as usize
}

/// Converts a PostgreSQL `Interval` into its 3 canonical integer lanes `(hi, lo, md)`.
///
/// # Safety
/// `iv`, `hi`, `lo`, and `md` must be valid non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_interval_lanes(
    iv: *const PgInterval,
    hi: *mut i64,
    lo: *mut i64,
    md: *mut i64,
) {
    if iv.is_null() || hi.is_null() || lo.is_null() || md.is_null() {
        return;
    }
    // SAFETY: `iv` is readable and delegates to `sift_col_interval_total/md`.
    let iv = unsafe { &*iv };
    // SAFETY: writes outputs.
    unsafe { sift_flip7_types_interval_to_lanes(iv.time, iv.day, iv.month, hi, lo, md) };
}

/// Reconstructs a `CurrentMemoryContext`-allocated `Interval` from its 3 lanes `(hi, lo, md)`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_lanes_interval(hi: i64, lo: i64, md: i64) -> *mut PgInterval {
    // SAFETY: allocates `PgInterval` in `CurrentMemoryContext`.
    let iv = unsafe {
        host_alloc_in(
            ptr::null_mut(),
            size_of::<PgInterval>(),
            align_of::<PgInterval>(),
            false,
        )
    }
    .cast::<PgInterval>();
    if iv.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `iv` is valid and writable.
    unsafe {
        sift_flip7_types_lanes_to_interval(
            hi,
            lo,
            md,
            ptr::addr_of_mut!((*iv).time),
            ptr::addr_of_mut!((*iv).day),
            ptr::addr_of_mut!((*iv).month),
        );
    }
    iv
}

unsafe fn set_numeric_exception(d: usize, v: *mut SiftColValue, lanes: usize) {
    let mut ptr_out: *const c_char = ptr::null();
    let mut len_out = 0u32;
    // SAFETY: detoasts numeric datum inside `PG_TRY`.
    let detoasted =
        unsafe { sift_flip7_types_numeric_datum_detoast(d, &mut ptr_out, &mut len_out) };
    for k in 0..lanes {
        // SAFETY: `v` has `lanes` writable slots.
        unsafe {
            (*v.add(k)).isnull = true;
            (*v.add(k)).overflow = true;
        }
    }
    // SAFETY: checks `numeric_is_nan` inside `PG_TRY`.
    if unsafe { sift_flip7_types_numeric_is_nan(detoasted) } {
        return;
    }
    // SAFETY: `v` is writable.
    unsafe {
        (*v).tag = SIFT_COLTAG_NUMBER;
        (*v).xp = ptr_out;
        (*v).xplen = len_out;
    }
}

/// Extracts all leaf lane values `v[0..max(def.lanes, 1)]` from PostgreSQL datum `d`.
///
/// # Safety
/// `def` must be readable and `v` must have room for `max(def.lanes, 1)` `SiftColValue`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_datum_values_att(
    def: *const SiftColDef,
    attlen: i16,
    attbyval: bool,
    d: usize,
    name: bool,
    v: *mut SiftColValue,
) {
    if def.is_null() || v.is_null() {
        return;
    }
    // SAFETY: caller guarantees `def` is readable.
    let dref = unsafe { &*def };
    let lanes = (dref.lanes as usize).max(1);
    for k in 0..lanes {
        // SAFETY: `v` has `lanes` writable slots.
        unsafe {
            let slot = &mut *v.add(k);
            *slot = SiftColValue::zeroed();
            slot.tag = SIFT_COLTAG_UNKNOWN;
        }
    }
    match dref.col_type {
        SIFT_COLT_INT2 => {
            // SAFETY: `v` is writable.
            unsafe { (*v).v.i = (d as i16) as i64 };
        }
        SIFT_COLT_INT4 | SIFT_COLT_DATE => {
            // SAFETY: `v` is writable.
            unsafe { (*v).v.i = (d as i32) as i64 };
        }
        SIFT_COLT_INT8
        | SIFT_COLT_TIMESTAMP
        | SIFT_COLT_TIMESTAMPTZ
        | SIFT_COLT_MONEY
        | SIFT_COLT_TIME => {
            // SAFETY: `v` is writable.
            unsafe { (*v).v.i = d as i64 };
        }
        SIFT_COLT_BOOL => {
            // SAFETY: `v` is writable.
            unsafe { (*v).v.i = i64::from((d & 0xFF) != 0) };
        }
        SIFT_COLT_ENUM => {
            // SAFETY: `v` is writable.
            unsafe { (*v).v.i = (d as u32 as i32) as i64 };
        }
        SIFT_COLT_FLOAT8 => {
            // SAFETY: `v` is writable.
            unsafe { (*v).v.f = f64::from_bits(d as u64) };
        }
        SIFT_COLT_NUMERIC => {
            let mut ptr_out: *const c_char = ptr::null();
            let mut len_out = 0u32;
            // SAFETY: detoasts numeric datum.
            let nd =
                unsafe { sift_flip7_types_numeric_datum_detoast(d, &mut ptr_out, &mut len_out) };
            if dref.store == SIFT_COLS_STR {
                let mut dscale = 0i32;
                let mut len = 0u32;
                // SAFETY: encodes numeric image.
                let img = unsafe { sift_col_numeric_image(nd, &mut len, &mut dscale) };
                // SAFETY: `v` has 2 slots for image numeric.
                unsafe {
                    (*v).v.s = img.cast::<c_char>();
                    (*v).len = len;
                    (*v.add(1)).v.i = dscale as i64;
                }
            } else if lanes == 1 {
                let mut key = 0i64;
                // SAFETY: decodes narrow numeric key.
                if unsafe { sift_col_numeric_leaf_key(dref.scale as c_int, nd, &mut key) } {
                    // SAFETY: `v` is writable.
                    unsafe { (*v).v.i = key };
                } else {
                    // SAFETY: records exception on `v`.
                    unsafe { set_numeric_exception(nd, v, lanes) };
                }
            } else {
                let mut hi = 0i64;
                let mut lo = 0i64;
                // SAFETY: decodes 128-bit numeric key.
                if unsafe {
                    sift_flip7_types_numeric_wide_datum(nd, dref.scale as c_int, &mut hi, &mut lo)
                } {
                    // SAFETY: `v` has 2 slots.
                    unsafe {
                        (*v).v.i = hi;
                        (*v.add(1)).v.i = lo;
                    }
                } else {
                    // SAFETY: records exception on `v`.
                    unsafe { set_numeric_exception(nd, v, lanes) };
                }
            }
        }
        _ => {
            // SAFETY: handles detoast / array / varlena / float4 / interval / opaque / text via C helper.
            unsafe { sift_flip7_types_datum_to_values(def, attlen, attbyval, d, name, v) };
            if (dref.col_type == SIFT_COLT_BYTEA || dref.col_type == SIFT_COLT_VARLENA)
                && def_shape(dref) != 0
            {
                // SAFETY: `v[0].v.s` holds the detoasted varlena pointer.
                let img_datum = unsafe { (*v).v.s as usize };
                // SAFETY: populates range/inet shape lanes `v[1..=2]`.
                unsafe { sift_col_shape_values(def, img_datum, v) };
            }
            let _ = def_arrlen_head(dref);
        }
    }
}

/// Extracts leaf lane values for a non-opaque leaf `def`.
///
/// # Safety
/// `def` and `v` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_datum_values(
    def: *const SiftColDef,
    d: usize,
    name: bool,
    v: *mut SiftColValue,
) {
    // SAFETY: delegates to `sift_col_datum_values_att`.
    unsafe { sift_col_datum_values_att(def, 0, false, d, name, v) };
}

/// Reconstructs a PostgreSQL `Datum` from leaf lane values `v` in memory context `cx`.
///
/// # Safety
/// `def`, `v`, and `cx` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_values_datum(
    def: *const SiftColDef,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    v: *const SiftColValue,
    cx: *mut HostMemCtx,
) -> usize {
    // SAFETY: delegates PG context-switched datum construction to `PG_TRY`-guarded C helper.
    unsafe { sift_flip7_types_values_to_datum(def, typid, typlen, typbyval, v, cx) }
}
