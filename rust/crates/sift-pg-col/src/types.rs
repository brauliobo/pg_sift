//! Host bridge for col types, dictcache, shape, and clustering (replaces `col_types.c`).

use crate::am::relation_access::attribute_info;
use crate::leaves::access;
use crate::leaves::values;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::AtomicU32;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am::relation_access::{sift_cpg_mcxt_current, sift_cpg_palloc};
use crate::host::f1::{
    sift_col_decimal_to_w128, sift_col_numimg_from_text, sift_col_numimg_to_text,
    sift_col_w128_to_decimal,
};
use crate::host::sys::{sift_col_numeric_key_exact, sift_cseg_dict_peek, sift_rs_cseg_dict_keep};
use crate::host::types::SiftW128C;
use crate::pg_prim::{sift_cpg_mcxt_create, sift_cpg_pfree};
use crate::pg_rs_call_out;
use sift_col_am::dictcache::DictKey;
use sift_pg_core::abi::SiftColDef;
use sift_pg_core::sys::root::col::abi::SiftColValue;

use sift_abi::col::{
    SIFT_COLT_BYTEA, SIFT_COLT_FLOAT4, SIFT_COLT_INTERVAL, SIFT_COLT_MACADDR, SIFT_COLT_MACADDR8,
    SIFT_COLT_OTHER, SIFT_COLT_TIMETZ, SIFT_COLT_UUID, SIFT_COLT_VARLENA,
};
use sift_abi::pg::USECS_PER_DAY as USECS_PER_DAY_I64;

pub use crate::datum_cache::{
    sift_flip7_col_emit_cluster_row, sift_flip7_col_unit_def_shape, sift_flip7_dc_alloc_bisect,
    sift_flip7_dc_alloc_bisect_slots, sift_flip7_dc_alloc_lens, sift_flip7_dc_backend_cache_kb,
    sift_flip7_dc_dict_meta, sift_flip7_dc_dict_set_built, sift_flip7_dc_entry_key,
    sift_flip7_dc_head_matches, sift_flip7_dc_index_loc, sift_flip7_dc_mem_allocated,
    sift_flip7_dc_note_hit, sift_flip7_dc_pin_register, sift_flip7_dc_register,
    sift_flip7_dc_rel_exists, sift_flip7_dc_retire_ring_slot, sift_flip7_dc_seg_key,
    sift_flip7_dc_snap_gen, sift_flip7_dc_snap_info, sift_flip7_shape_decide,
    sift_flip7_shape_elem_key, sift_flip7_shape_fmgr_init, sift_flip7_shape_inet_info,
    sift_flip7_shape_range_deser, sift_flip7_shape_range_elem_oid,
    sift_flip7_types_values_to_datum,
};

pub(super) static RETIRE_RING_CUR: AtomicU32 = AtomicU32::new(0);

pub(super) const USECS_PER_DAY_I128: i128 = USECS_PER_DAY_I64 as i128;

pub(super) use crate::host::types::SiftCLensC;

// ---- col_types.rs host wrappers ----

pub unsafe fn sift_flip7_types_desc_att_base_oid(desc: *const c_void, attno: c_int) -> u32 {
    let aq = unsafe { attribute_info(desc as *mut c_void, attno as i16) };
    let mut bc_res: u64 = 0;
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { access::sift_cm_base_type(u64::from(aq.type_oid), &mut bc_res, &mut eb) };
    bc_res as u32
}

pub unsafe fn sift_flip7_types_desc_att_name(desc: *const c_void, attno: c_int) -> *const c_char {
    let aq = unsafe { attribute_info(desc as *mut c_void, attno as i16) };
    aq.name
}

pub unsafe fn sift_flip7_types_format_type(typid: u32) -> *mut c_char {
    let mut c_res = ptr::null_mut();
    if unsafe {
        values::sift_cm_types_format_type(typid as u64, &mut c_res, &mut SiftErrBuf::default())
            == SiftStatus::Ok
    } {
        c_res.cast()
    } else {
        ptr::null_mut()
    }
}

pub unsafe fn sift_flip7_types_att_info(
    att: *const c_void,
    base_oid: &mut u32,
    typmod: &mut i32,
) -> *const c_char {
    let mut c_i0: i64 = 0;
    let mut c_p1 = ptr::null_mut();
    let mut c_u0: u64 = 0;
    unsafe { values::sift_cm_types_att_info(att as *mut c_void, &mut c_u0, &mut c_i0, &mut c_p1) };
    *base_oid = c_u0 as u32;
    *typmod = c_i0 as i32;
    c_p1.cast()
}

pub unsafe fn sift_flip7_types_varlena_payload(d: usize, len_out: &mut u32) -> *const u8 {
    let p = d as *const u8;
    let b0 = unsafe { *p };
    if (b0 & 1) != 0 {
        if b0 == 1 {
            return ptr::null(); // external toast
        }
        let len = (b0 >> 1) as u32;
        *len_out = len.saturating_sub(1);
        return unsafe { p.add(1) };
    }
    if (b0 & 3) != 0 {
        return ptr::null(); // compressed
    }
    let len = unsafe { *p.cast::<u32>() } >> 2;
    *len_out = len.saturating_sub(4);
    unsafe { p.add(4) }
}

pub unsafe fn sift_flip7_types_numeric_fits(scale: c_int, value: usize) -> bool {
    let mut c_res: bool = false;
    unsafe {
        values::sift_cm_types_numeric_fits(
            value as u64,
            scale as i64,
            &mut c_res,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok
            && c_res
    }
}

pub unsafe fn sift_flip7_types_numeric_is_nan(value: usize) -> bool {
    let mut c_res: bool = false;
    unsafe {
        values::sift_cm_types_numeric_is_nan(value as u64, &mut c_res, &mut SiftErrBuf::default())
            == SiftStatus::Ok
            && c_res
    }
}

pub unsafe fn sift_flip7_types_numeric_is_special_or_scale(
    value: usize,
    expected_scale: c_int,
) -> bool {
    let mut c_res: bool = false;
    unsafe {
        values::sift_cm_types_numeric_is_special_or_scale(
            value as u64,
            expected_scale as i64,
            &mut c_res,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok
            && c_res
    }
}

pub unsafe fn sift_flip7_types_numeric_key_slow(scale: c_int, value: usize, round: c_int) -> i64 {
    let mut c_res: i64 = 0;
    if unsafe {
        values::sift_cm_types_numeric_key_slow(
            value as u64,
            scale as i64,
            round as i64,
            &mut c_res,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok
    } {
        c_res
    } else {
        0
    }
}

pub unsafe fn sift_flip7_types_key_numeric(scale: c_int, key: i64) -> usize {
    let mut c_res: u64 = 0;
    if unsafe {
        values::sift_cm_types_key_numeric(key, scale as i64, &mut c_res, &mut SiftErrBuf::default())
            == SiftStatus::Ok
    } {
        c_res as usize
    } else {
        0
    }
}

pub unsafe fn sift_flip7_types_numeric_wide_key(
    scale: c_int,
    value: usize,
    round: c_int,
    hi: *mut i64,
    lo: *mut i64,
) -> c_int {
    let mut c_res = ptr::null_mut();
    if !unsafe {
        values::sift_cm_types_numeric_wide_key(
            value as u64,
            scale as i64,
            round as i64,
            &mut c_res,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok
    } || c_res.is_null()
    {
        return 2;
    }
    let txt = c_res.cast::<c_char>();
    let mut v = SiftW128C::default();
    let st = unsafe { sift_col_decimal_to_w128(txt, 0, &mut v) };
    unsafe { sift_cpg_pfree(txt.cast()) };
    let val = match st {
        0 => v,
        1 => SiftW128C::from_i128(i128::MAX),
        -1 => SiftW128C::from_i128(i128::MIN),
        _ => v,
    };
    unsafe {
        *hi = val.hi;
        *lo = (val.lo ^ (1u64 << 63)) as i64;
    }
    match st {
        0 => 0,
        1 => 1,
        -1 => -1,
        _ => 2,
    }
}

pub unsafe fn sift_flip7_types_w128_numeric(hi: i64, lo: i64, scale: c_int) -> usize {
    let w = SiftW128C { lo: lo as u64, hi };
    let v = w.to_i128();
    if (0..=18).contains(&scale) && v == i128::from(v as i64) {
        return unsafe { sift_flip7_types_key_numeric(scale, v as i64) };
    }
    let mut txt = [0; 96];
    unsafe { sift_col_w128_to_decimal(w, scale, txt.as_mut_ptr()) };
    let mut c_res: u64 = 0;
    if unsafe {
        values::sift_cm_types_w128_numeric(
            txt.as_mut_ptr().cast(),
            &mut c_res,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok
    } {
        c_res as usize
    } else {
        0
    }
}

pub unsafe fn sift_flip7_types_numeric_image(
    value: usize,
    len: *mut u32,
    dscale: *mut i32,
) -> *mut u8 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let c_b0: bool = false;
        let mut c_i1: i64 = 0;
        let mut c_p0 = ptr::null_mut();
        if !(values::sift_cm_types_numeric_image(
            value as u64,
            c_b0,
            &mut c_p0,
            &mut c_i1,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok)
            || c_p0.is_null()
        {
            return ptr::null_mut();
        }
        let txt = c_p0.cast::<c_char>();
        let tlen = core::ffi::CStr::from_ptr(txt).to_bytes().len();
        let max_len = tlen + 16;
        let mut img = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let ok = sift_cpg_palloc(
            sift_cpg_mcxt_current().cast(),
            max_len,
            false,
            &mut img,
            &mut eb,
        ) == SiftStatus::Ok;
        if !ok {
            sift_cpg_pfree(txt.cast());
            return ptr::null_mut();
        }
        let mut dsc = 0i32;
        let n = sift_col_numimg_from_text(txt, img.cast(), &mut dsc);
        sift_cpg_pfree(txt.cast());

        *len = n;
        *dscale = dsc;

        img.cast()
    }
}

pub unsafe fn sift_flip7_types_nan_numeric() -> usize {
    let mut c_res: u64 = 0;
    if unsafe {
        values::sift_cm_types_w128_numeric(
            c"NaN".as_ptr().cast_mut().cast(),
            &mut c_res,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok
    } {
        c_res as usize
    } else {
        0
    }
}

pub unsafe fn sift_flip7_types_numeric_datum_detoast(
    d: usize,
    out_ptr: &mut *const c_char,
    out_len: &mut u32,
) -> usize {
    let mut c_p0 = ptr::null_mut();
    let mut c_u1: u64 = 0;
    let mut c_u2: u64 = 0;
    let _ = unsafe {
        values::sift_cm_types_numeric_datum_detoast(
            d as u64,
            &mut c_p0,
            &mut c_u1,
            &mut c_u2,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok
    };
    *out_ptr = c_p0.cast();
    *out_len = c_u1 as u32;
    c_u2 as usize
}

pub unsafe fn sift_flip7_types_numeric_wide_datum(
    d: usize,
    scale: c_int,
    hi: &mut i64,
    lo: &mut i64,
) -> bool {
    if unsafe { sift_flip7_types_numeric_is_nan(d) } {
        return false;
    }
    let mut c_i1: i64 = 0;
    let mut c_p0 = ptr::null_mut();
    if !unsafe {
        values::sift_cm_types_numeric_image(
            d as u64,
            true,
            &mut c_p0,
            &mut c_i1,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok
    } || c_p0.is_null()
    {
        return false;
    }
    let txt = c_p0.cast::<c_char>();
    let nscale = c_i1 as c_int;
    let mut wv = SiftW128C::default();
    let ok = nscale == scale && unsafe { sift_col_decimal_to_w128(txt, scale, &mut wv) } == 0;
    unsafe { sift_cpg_pfree(txt.cast()) };
    if ok {
        *hi = wv.hi;
        *lo = (wv.lo ^ (1u64 << 63)) as i64;
    }
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_numeric_key(scale: c_int, value: usize, round: c_int) -> i64 {
    let mut key = 0i64;
    if round == 0 && unsafe { sift_col_numeric_key_exact(scale, value, &mut key) } {
        return key;
    }
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0i64, |out, eb| {
            let mut c_res: i64 = 0;
            let st = values::sift_cm_types_numeric_key_slow(
                value as u64,
                scale as i64,
                round as i64,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_image_numeric(img: *const u8, len: u32, dscale: i32) -> usize {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut txt = [0; 1 + 131_072 + 1 + 16_383 + 1];
        if sift_col_numimg_to_text(img, len, dscale, txt.as_mut_ptr(), txt.len() as u32) == 0 {
            pg_rs_call_out(ptr::null_mut(), 0usize, |_out, eb| {
                values::sift_cm_col_image_numeric(len as u64, eb)
            });
        }

        pg_rs_call_out(ptr::null_mut(), 0usize, |out, eb| {
            let mut c_res: u64 = 0;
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
    let d = unsafe { sift_cseg_dict_peek(seg, col) };
    if !d.is_null() {
        return d;
    }
    let mut key = DictKey::default();
    let mut seg_mcxt = ptr::null_mut();
    unsafe { sift_flip7_dc_seg_key(seg, col, 0, &mut key, &mut seg_mcxt) };
    let cx = unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_cpg_mcxt_create(
                seg_mcxt,
                c"sift cache segment dictionary".as_ptr(),
                true,
                out,
                eb,
            )
        })
    };
    let loaded = unsafe { load(seg, col, cx) };
    unsafe { sift_rs_cseg_dict_keep(seg, col, cx, loaded) }
}

pub unsafe fn sift_flip7_types_interval_to_lanes(
    time: i64,
    day: i32,
    month: i32,
    hi: *mut i64,
    lo: *mut i64,
    md: *mut i64,
) {
    let total = (time as i128) + ((day as i128) + (month as i128) * 30) * USECS_PER_DAY_I128;
    unsafe {
        *hi = (total >> 64) as i64;
        *lo = ((total as u64) ^ (1u64 << 63)) as i64;
        *md = ((month as i64) << 32) | ((day as u32) as i64);
    }
}

pub unsafe fn sift_flip7_types_lanes_to_interval(
    hi: i64,
    lo: i64,
    md: i64,
    time: *mut i64,
    day: *mut i32,
    month: *mut i32,
) {
    let total = ((hi as i128) << 64) | (((lo as u64) ^ (1u64 << 63)) as i128);
    let m = (md >> 32) as i32;
    let d = (md as u32) as i32;
    let t = total - ((d as i128) + (m as i128) * 30) * USECS_PER_DAY_I128;
    unsafe {
        *time = t as i64;
        *day = d;
        *month = m;
    }
}

pub unsafe fn sift_flip7_types_datum_to_values(
    def: *const SiftColDef,
    attlen: i16,
    attbyval: bool,
    d: usize,
    name: bool,
    v: *mut SiftColValue,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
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
                return;
            }
            SIFT_COLT_FLOAT4 => {
                val.v.f = sift_pg_base::pg::float4::wide(f32::from_bits(d as u32));
                return;
            }
            SIFT_COLT_BYTEA | SIFT_COLT_VARLENA | SIFT_COLT_INTERVAL | SIFT_COLT_OTHER => {}
            _ => {
                if name {
                    val.v.s = d as *const c_char;
                    val.len = core::ffi::CStr::from_ptr(val.v.s).to_bytes().len() as u32;
                    return;
                }
                let mut c_i1: i64 = 0;
                let mut c_p0 = ptr::null_mut();
                let mut eb = SiftErrBuf::default();
                if access::sift_cm_payload(d as u64, &mut c_p0, &mut c_i1, &mut eb)
                    == SiftStatus::Ok
                {
                    val.v.s = c_p0.cast();
                    val.len = c_i1 as u32;
                }
                return;
            }
        }
        let _ = values::sift_cm_types_datum_to_values(
            def as *mut c_void,
            v.cast(),
            d as u64,
            attlen as i64,
            attbyval,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok;
    }
}

unsafe extern "C" {
    pub fn sift_flip7_types_classify_extra(typid: u32) -> u8;
    pub fn sift_flip7_types_is_array(typid: u32) -> bool;
}
