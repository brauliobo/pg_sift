use crate::am::relation_access::attribute_info;
pub use crate::datum_cache::{
    SiftFlip7ShapeRangeDeserArgs, sift_flip7_col_emit_cluster_row, sift_flip7_col_unit_def_shape,
    sift_flip7_dc_alloc_bisect, sift_flip7_dc_alloc_bisect_slots, sift_flip7_dc_alloc_lens,
    sift_flip7_dc_backend_cache_kb, sift_flip7_dc_dict_meta, sift_flip7_dc_dict_set_built, sift_flip7_dc_entry_key,
    sift_flip7_dc_head_matches, sift_flip7_dc_index_loc, sift_flip7_dc_mem_allocated, sift_flip7_dc_note_hit,
    sift_flip7_dc_pin_register, sift_flip7_dc_register, sift_flip7_dc_rel_exists, sift_flip7_dc_retire_ring_slot,
    sift_flip7_dc_seg_key, sift_flip7_dc_snap_gen, sift_flip7_dc_snap_info, sift_flip7_shape_decide,
    sift_flip7_shape_elem_key, sift_flip7_shape_fmgr_init, sift_flip7_shape_inet_info, sift_flip7_shape_range_deser,
    sift_flip7_shape_range_elem_oid, sift_flip7_types_values_to_datum,
};
use crate::host::f1::{
    sift_col_decimal_to_w128, sift_col_numimg_from_text, sift_col_numimg_to_text, sift_col_w128_to_decimal,
};
use crate::host::sys::{sift_col_numeric_key_exact, sift_cseg_dict_peek, sift_rs_cseg_dict_keep};
use crate::host::types::SiftW128C;
use crate::leaves::{access, values};
use crate::pg_prim::{sift_cpg_mcxt_create, sift_cpg_pfree};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::AtomicU32;
use sift_abi::col::{
    SIFT_COLT_BYTEA, SIFT_COLT_FLOAT4, SIFT_COLT_INTERVAL, SIFT_COLT_MACADDR, SIFT_COLT_MACADDR8, SIFT_COLT_OTHER,
    SIFT_COLT_TIMETZ, SIFT_COLT_UUID, SIFT_COLT_VARLENA,
};
use sift_abi::pg::USECS_PER_DAY as USECS_PER_DAY_I64;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_col_am::dictcache::DictKey;
use sift_host::SiftError;
use sift_pg_base::guard::{call_host, host_out};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_core::abi::SiftColDef;
use sift_pg_core::sys::root::col::abi::{PgInterval, SiftColValue};

pub(super) static RETIRE_RING_CUR: AtomicU32 = AtomicU32::new(0);
pub(super) const USECS_PER_DAY_I128: i128 = USECS_PER_DAY_I64 as i128;
pub(super) use crate::host::types::SiftCLensC;

pub unsafe fn sift_flip7_types_desc_att_base_oid(
    desc: *const sift_abi::PgTupleDesc,
    attno: c_int,
) -> Result<u32, SiftError> {
    // SAFETY: caller guarantees `desc` is a valid `TupleDesc` and `attno` is in range.
    unsafe {
        let aq = attribute_info(desc.cast_mut().cast(), attno as i16);
        host_out(0u64, |o, eb| access::sift_cm_base_type(u64::from(aq.type_oid), o, eb)).map(|oid| oid as u32)
    }
}

pub unsafe fn sift_flip7_types_desc_att_name(desc: *const sift_abi::PgTupleDesc, attno: c_int) -> *const c_char {
    // SAFETY: caller guarantees `desc` is a valid `TupleDesc` and `attno` is in range.
    unsafe { attribute_info(desc.cast_mut().cast(), attno as i16) }.name
}

pub fn sift_flip7_types_format_type(typid: u32) -> Result<*mut c_char, SiftError> {
    // SAFETY: `typid` is a plain OID.
    host_out(ptr::null_mut(), |o, eb| unsafe { values::sift_cm_types_format_type(u64::from(typid), o, eb) })
        .map(|p| p.cast())
}

pub unsafe fn sift_flip7_types_att_info(att: *const c_void, base_oid: &mut u32, typmod: &mut i32) -> *const c_char {
    let (mut c_i0, mut c_p1, mut c_u0) = (0i64, ptr::null_mut(), 0u64);
    // SAFETY: caller guarantees `att` is a valid `Form_pg_attribute`.
    unsafe { values::sift_cm_types_att_info(att.cast_mut().cast(), &mut c_u0, &mut c_i0, &mut c_p1) };
    *base_oid = c_u0 as u32;
    *typmod = c_i0 as i32;
    c_p1.cast()
}

pub unsafe fn sift_flip7_types_varlena_payload(d: usize, len_out: &mut u32) -> *const u8 {
    // SAFETY: caller guarantees `d` is a valid varlena datum pointer.
    unsafe {
        let p = d as *const u8;
        let b0 = *p;
        if (b0 & 1) != 0 {
            if b0 == 1 {
                return ptr::null();
            }
            *len_out = u32::from(b0 >> 1).saturating_sub(1);
            return p.add(1);
        }
        if (b0 & 3) != 0 {
            return ptr::null();
        }
        *len_out = (p.cast::<u32>().read_unaligned() >> 2).saturating_sub(4);
        p.add(4)
    }
}

pub unsafe fn sift_flip7_types_numeric_fits(scale: c_int, value: usize) -> Result<bool, SiftError> {
    // SAFETY: caller guarantees `value` is a valid PostgreSQL `Numeric` datum.
    host_out(false, |o, eb| unsafe { values::sift_cm_types_numeric_fits(value as u64, i64::from(scale), o, eb) })
}

pub unsafe fn sift_flip7_types_numeric_is_nan(value: usize) -> Result<bool, SiftError> {
    // SAFETY: caller guarantees `value` is a valid PostgreSQL `Numeric` datum.
    host_out(false, |o, eb| unsafe { values::sift_cm_types_numeric_is_nan(value as u64, o, eb) })
}

pub unsafe fn sift_flip7_types_numeric_is_special_or_scale(
    value: usize,
    expected_scale: c_int,
) -> Result<bool, SiftError> {
    // SAFETY: caller guarantees `value` is a valid PostgreSQL `Numeric` datum.
    host_out(false, |o, eb| unsafe {
        values::sift_cm_types_numeric_is_special_or_scale(value as u64, i64::from(expected_scale), o, eb)
    })
}

pub unsafe fn sift_flip7_types_numeric_key_slow(scale: c_int, value: usize, round: c_int) -> Result<i64, SiftError> {
    // SAFETY: caller guarantees `value` is a valid PostgreSQL `Numeric` datum.
    host_out(0i64, |o, eb| unsafe {
        values::sift_cm_types_numeric_key_slow(value as u64, i64::from(scale), i64::from(round), o, eb)
    })
}

pub fn sift_flip7_types_key_numeric(scale: c_int, key: i64) -> Result<usize, SiftError> {
    // SAFETY: `scale` and `key` are plain integers.
    host_out(0u64, |o, eb| unsafe { values::sift_cm_types_key_numeric(key, i64::from(scale), o, eb) })
        .map(|d| d as usize)
}

pub unsafe fn sift_flip7_types_numeric_wide_key(
    scale: c_int,
    value: usize,
    round: c_int,
    hi: *mut i64,
    lo: *mut i64,
) -> Result<c_int, SiftError> {
    // SAFETY: caller guarantees `value` is a valid `Numeric` datum and `hi`/`lo` are writable.
    unsafe {
        let c_res = host_out(ptr::null_mut(), |o, eb| {
            values::sift_cm_types_numeric_wide_key(value as u64, i64::from(scale), i64::from(round), o, eb)
        })?;
        if c_res.is_null() {
            return Ok(2);
        }
        let txt = c_res.cast::<c_char>();
        let mut v = SiftW128C::default();
        let st = sift_col_decimal_to_w128(txt, 0, &mut v);
        sift_cpg_pfree(txt.cast());
        let val = match st {
            1 => SiftW128C::from_i128(i128::MAX),
            -1 => SiftW128C::from_i128(i128::MIN),
            _ => v,
        };
        *hi = val.hi;
        *lo = (val.lo ^ (1u64 << 63)) as i64;
        Ok(match st {
            0 | 1 | -1 => st,
            _ => 2,
        })
    }
}

pub fn sift_flip7_types_w128_numeric(hi: i64, lo: i64, scale: c_int) -> Result<usize, SiftError> {
    let w = SiftW128C { lo: lo as u64, hi };
    let v = w.to_i128();
    if (0..=18).contains(&scale) && v == i128::from(v as i64) {
        return sift_flip7_types_key_numeric(scale, v as i64);
    }
    let mut txt = [0; 96];
    // SAFETY: `txt` has 96 bytes (>= `SIFT_COL_W128_TEXT`) and is NUL-terminated by `sift_col_w128_to_decimal`.
    unsafe {
        sift_col_w128_to_decimal(w, scale, txt.as_mut_ptr());
        host_out(0u64, |o, eb| values::sift_cm_types_w128_numeric(txt.as_mut_ptr().cast(), o, eb)).map(|d| d as usize)
    }
}

pub unsafe fn sift_flip7_types_numeric_image(
    value: usize,
    len: *mut u32,
    dscale: *mut i32,
) -> Result<*mut u8, SiftError> {
    // SAFETY: caller guarantees `value` is a valid `Numeric` datum and `len`/`dscale` are writable.
    unsafe {
        let mut c_p0 = ptr::null_mut();
        call_host(|eb| values::sift_cm_types_numeric_image(value as u64, &mut c_p0, eb))?;
        let txt = c_p0.cast::<c_char>();
        let max_len = sift_pg_base::cstr::cstr_bytes(txt).len() + 16;
        let img = McxtRef::from_raw(ptr::null_mut()).alloc_zeroed_slice::<u8>(max_len)?.as_mut_ptr();
        let mut dsc = 0i32;
        let n = sift_col_numimg_from_text(txt, img, &mut dsc);
        sift_cpg_pfree(txt.cast());
        *len = n;
        *dscale = dsc;
        Ok(img)
    }
}

pub fn sift_flip7_types_nan_numeric() -> Result<usize, SiftError> {
    // SAFETY: `"NaN"` is a static NUL-terminated C string.
    host_out(0u64, |o, eb| unsafe { values::sift_cm_types_w128_numeric(c"NaN".as_ptr().cast_mut().cast(), o, eb) })
        .map(|d| d as usize)
}

pub unsafe fn sift_flip7_types_numeric_datum_detoast(
    d: usize,
    out_ptr: &mut *const c_char,
    out_len: &mut u32,
) -> Result<usize, SiftError> {
    let (mut c_p0, mut c_u1, mut c_u2) = (ptr::null_mut(), 0u64, 0u64);
    // SAFETY: caller guarantees `d` is a valid `Numeric` datum.
    call_host(|eb| unsafe {
        values::sift_cm_types_numeric_datum_detoast(d as u64, &mut c_p0, &mut c_u1, &mut c_u2, eb)
    })?;
    *out_ptr = c_p0.cast();
    *out_len = c_u1 as u32;
    Ok(c_u2 as usize)
}

pub unsafe fn sift_flip7_types_numeric_wide_datum(
    d: usize,
    scale: c_int,
    hi: &mut i64,
    lo: &mut i64,
) -> Result<bool, SiftError> {
    // SAFETY: caller guarantees `d` is a valid `Numeric` datum.
    unsafe {
        if sift_flip7_types_numeric_is_special_or_scale(d, scale)? {
            return Ok(false);
        }
        let mut c_p0 = ptr::null_mut();
        call_host(|eb| values::sift_cm_types_numeric_image(d as u64, &mut c_p0, eb))?;
        let txt = c_p0.cast::<c_char>();
        let mut wv = SiftW128C::default();
        let ok = sift_col_decimal_to_w128(txt, scale, &mut wv) == 0;
        sift_cpg_pfree(txt.cast());
        if ok {
            *hi = wv.hi;
            *lo = (wv.lo ^ (1u64 << 63)) as i64;
        }
        Ok(ok)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_numeric_key(scale: c_int, value: usize, round: c_int) -> i64 {
    // SAFETY: C caller guarantees `value` is a valid `Numeric` datum with no Rust `Drop` frames on the stack.
    unsafe {
        if let Some(key) = (round == 0).then(|| sift_col_numeric_key_exact(scale, value)).flatten() {
            return key;
        }
        pg_global::call_out(0i64, |out, eb| {
            let mut c_res = 0i64;
            let st = values::sift_cm_types_numeric_key_slow(
                value as u64,
                i64::from(scale),
                i64::from(round),
                &mut c_res,
                eb,
            );
            if st == SiftStatus::Ok {
                *out = c_res;
            }
            st
        })
    }
}

pub unsafe extern "C" fn sift_col_image_numeric(img: *const u8, len: u32, dscale: i32) -> usize {
    // SAFETY: C caller guarantees `img` is valid for `len` bytes with no Rust `Drop` frames on the stack.
    unsafe {
        let mut txt = [0; 1 + 131_072 + 1 + 16_383 + 1];
        if sift_col_numimg_to_text(img, len, dscale, txt.as_mut_ptr(), txt.len() as u32) == 0 {
            pg_global::call_out(0usize, |_out, eb| values::sift_cm_col_image_numeric(u64::from(len), eb));
        }
        pg_global::call_out(0usize, |out, eb| {
            let mut c_res = 0u64;
            let st = values::sift_cm_types_w128_numeric(txt.as_mut_ptr().cast(), &mut c_res, eb);
            if st == SiftStatus::Ok {
                *out = c_res as usize;
            }
            st
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_dict_cached(
    seg: *mut c_void,
    col: c_int,
    load: unsafe extern "C" fn(*mut c_void, c_int, *mut HostMemCtx) -> *mut c_void,
) -> *mut c_void {
    // SAFETY: C caller guarantees `seg` and `load` are valid with no Rust `Drop` frames on the stack.
    unsafe {
        let d = sift_cseg_dict_peek(seg.cast(), col);
        if !d.is_null() {
            return d.cast();
        }
        let (mut key, mut seg_mcxt) = (DictKey::default(), ptr::null_mut());
        sift_flip7_dc_seg_key(seg.cast(), col, 0, &mut key, &mut seg_mcxt);
        let cx = pg_global::call_out(ptr::null_mut(), |out, eb| {
            sift_cpg_mcxt_create(seg_mcxt, c"sift cache segment dictionary".as_ptr(), true, out, eb)
        });
        let loaded = load(seg, col, cx);
        sift_rs_cseg_dict_keep(seg, col, cx, loaded)
    }
}

pub fn sift_flip7_types_interval_to_lanes(iv: &PgInterval) -> [i64; 3] {
    let total = i128::from(iv.time) + (i128::from(iv.day) + i128::from(iv.month) * 30) * USECS_PER_DAY_I128;
    let hi = (total >> 64) as i64;
    let lo = ((total as u64) ^ (1u64 << 63)) as i64;
    let md = (i64::from(iv.month) << 32) | i64::from(iv.day as u32);
    [hi, lo, md]
}

pub fn sift_flip7_types_lanes_to_interval([hi, lo, md]: [i64; 3]) -> PgInterval {
    let total = (i128::from(hi) << 64) | i128::from((lo as u64) ^ (1u64 << 63));
    let (month, day) = ((md >> 32) as i32, (md as u32) as i32);
    let time = total - (i128::from(day) + i128::from(month) * 30) * USECS_PER_DAY_I128;
    PgInterval { time: time as i64, day, month }
}

pub unsafe fn sift_flip7_types_datum_to_values(
    def: *const SiftColDef,
    attlen: i16,
    attbyval: bool,
    d: usize,
    name: bool,
    v: *mut SiftColValue,
) -> Result<(), SiftError> {
    // SAFETY: caller guarantees `def`, `v`, and datum `d` match `def.col_type`.
    unsafe {
        let (ty, val) = ((*def).col_type, &mut *v);
        match ty {
            SIFT_COLT_UUID | SIFT_COLT_MACADDR | SIFT_COLT_MACADDR8 | SIFT_COLT_TIMETZ => {
                val.v.s = d as *const c_char;
                val.len = match ty {
                    SIFT_COLT_UUID => 16,
                    SIFT_COLT_MACADDR => 6,
                    SIFT_COLT_MACADDR8 => 8,
                    _ => 12,
                };
                return Ok(());
            }
            SIFT_COLT_FLOAT4 => {
                val.v.f = sift_pg_base::pg::float4::wide(f32::from_bits(d as u32));
                return Ok(());
            }
            SIFT_COLT_BYTEA | SIFT_COLT_VARLENA | SIFT_COLT_INTERVAL | SIFT_COLT_OTHER => {}
            _ => {
                if name {
                    val.v.s = d as *const c_char;
                    val.len = sift_pg_base::cstr::cstr_bytes(val.v.s).len() as u32;
                    return Ok(());
                }
                let (mut c_i1, mut c_p0) = (0i64, ptr::null_mut());
                call_host(|eb| access::sift_cm_payload(d as u64, &mut c_p0, &mut c_i1, eb))?;
                val.v.s = c_p0.cast();
                val.len = c_i1 as u32;
                return Ok(());
            }
        }
        call_host(|eb| {
            values::sift_cm_types_datum_to_values(
                def.cast_mut().cast(),
                v.cast(),
                d as u64,
                i64::from(attlen),
                attbyval,
                eb,
            )
        })
    }
}

unsafe extern "C" {
    pub fn sift_flip7_types_classify_extra(typid: u32) -> u8;
    pub fn sift_flip7_types_is_array(typid: u32) -> bool;
}

#[test]
fn interval_lanes_preserve_mixed_signs_and_limits() {
    for (time, day, month) in [(0, 0, 0), (-1, 30, -1), (i64::MIN, i32::MIN, i32::MAX), (i64::MAX, i32::MAX, i32::MIN)]
    {
        let lanes = sift_flip7_types_interval_to_lanes(&PgInterval { time, day, month });
        let iv = sift_flip7_types_lanes_to_interval(lanes);
        assert_eq!((iv.time, iv.day, iv.month), (time, day, month));
    }
}
