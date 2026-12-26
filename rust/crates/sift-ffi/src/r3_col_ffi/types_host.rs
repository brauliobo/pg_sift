//! Host bridge for col types, dictcache, shape, and clustering (replaces `col_types.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::flip2_f1::wide::{
    SiftW128C, sift_col_decimal_to_w128, sift_col_numimg_from_text, sift_col_numimg_to_text,
    sift_col_w128_to_decimal,
};
use crate::flip7_core_root::col_abi::{SiftColDef, SiftColSel, SiftColValue};
use crate::flip7_core_root::col_cluster::SiftLeafClust;
use crate::flip7_core_root::col_dictcache::DictKey;
use crate::flip7_core_root::col_dictcache_api::{sift_cseg_dict_peek, sift_rs_cseg_dict_keep};
use crate::flip7_core_root::col_types::sift_col_numeric_key_exact;
use crate::r3_col_ffi::am_host_a::{
    cm_op, cm_q, cm_rel_info, sift_cpg_cstr_to_text, sift_cpg_mcxt_current, sift_cpg_mcxt_switch,
    sift_cpg_palloc, sift_cpg_srf_put,
};
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_f8_datum, sift_cpg_mcxt_create, sift_cpg_mcxt_mem_alloc_rec, sift_cpg_pfree,
};
use crate::r3_f1_bm_ffi::seg::{BisectSlotC, SiftCBisectC, SiftCBisectSlotsC};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

use sift_abi::col::{
    SIFT_COLT_BOOL, SIFT_COLT_BYTEA, SIFT_COLT_DATE, SIFT_COLT_ENUM, SIFT_COLT_FLOAT4,
    SIFT_COLT_FLOAT8, SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_INT8, SIFT_COLT_INTERVAL,
    SIFT_COLT_MACADDR, SIFT_COLT_MACADDR8, SIFT_COLT_MONEY, SIFT_COLT_NUMERIC, SIFT_COLT_OTHER,
    SIFT_COLT_TEXT, SIFT_COLT_TIME, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ, SIFT_COLT_TIMETZ,
    SIFT_COLT_UUID, SIFT_COLT_VARLENA,
};
use sift_abi::pg::{NAMEDATALEN, NAMEOID, USECS_PER_DAY as USECS_PER_DAY_I64};

pub(crate) use super::types_host_b::{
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

unsafe extern "C" {
    pub(super) fn sift_cm_types_q(op: i32, c: *mut CpgCall);
    pub(super) fn sift_cm_types_op(op: i32, c: *mut CpgCall, err: *mut SiftErrBuf) -> SiftStatus;
}

pub(super) use crate::r3_f1_ws_ffi::scan::pg_ext_rs::SiftCLensC;

#[inline]
pub(crate) unsafe fn sift_cm_types_op_pub(
    op: i32,
    c: *mut CpgCall,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_cm_types_op(op, c, err) }
}

#[inline]
pub(super) unsafe fn ty_q(op: i32, c: &mut CpgCall) {
    unsafe { sift_cm_types_q(op, c) };
}

#[inline]
pub(super) unsafe fn ty_op_quiet(op: i32, c: &mut CpgCall) -> bool {
    let mut eb = SiftErrBuf::default();
    unsafe { sift_cm_types_op(op, c, &mut eb) == SiftStatus::Ok }
}

// ---- col_types.rs host wrappers ----

pub(crate) unsafe fn sift_flip7_types_classify_extra(typid: u32) -> u8 {
    let mut c = CpgCall::default();
    c.u[0] = typid as u64;
    unsafe { ty_q(1, &mut c) };
    c.u[1] as u8
}

pub(crate) unsafe fn sift_flip7_types_desc_att_base_oid(desc: *const c_void, attno: c_int) -> u32 {
    let mut aq = CpgCall::default();
    aq.p[0] = desc as *mut c_void;
    aq.i[0] = attno as i64;
    unsafe { cm_q(20, &mut aq) };
    let mut bc = CpgCall::default();
    bc.i[0] = 11;
    bc.u[0] = aq.u[0];
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { cm_op(14, &mut bc, &mut eb) };
    bc.u[1] as u32
}

pub(crate) unsafe fn sift_flip7_types_desc_att_name(
    desc: *const c_void,
    attno: c_int,
) -> *const c_char {
    let mut aq = CpgCall::default();
    aq.p[0] = desc as *mut c_void;
    aq.i[0] = attno as i64;
    unsafe { cm_q(20, &mut aq) };
    aq.p[2].cast()
}

pub(crate) unsafe fn sift_flip7_types_format_type(typid: u32) -> *mut c_char {
    let mut c = CpgCall::default();
    c.u[0] = typid as u64;
    if unsafe { ty_op_quiet(1, &mut c) } {
        c.p[0].cast()
    } else {
        ptr::null_mut()
    }
}

pub(crate) unsafe fn sift_flip7_types_att_info(
    att: *const c_void,
    base_oid: *mut u32,
    typmod: *mut i32,
) -> *const c_char {
    let mut c = CpgCall::default();
    c.p[0] = att as *mut c_void;
    unsafe { ty_q(2, &mut c) };
    unsafe {
        *base_oid = c.u[0] as u32;
        *typmod = c.i[0] as i32;
    }
    c.p[1].cast()
}

pub(crate) unsafe fn sift_flip7_types_is_array(typid: u32) -> bool {
    let mut c = CpgCall::default();
    c.u[0] = typid as u64;
    unsafe { ty_q(3, &mut c) };
    c.b[0]
}

pub(crate) unsafe fn sift_flip7_types_varlena_payload(d: usize, len_out: *mut u32) -> *const u8 {
    let p = d as *const u8;
    let b0 = unsafe { *p };
    if (b0 & 1) != 0 {
        if b0 == 1 {
            return ptr::null(); // external toast
        }
        let len = (b0 >> 1) as u32;
        unsafe { *len_out = len.saturating_sub(1) };
        return unsafe { p.add(1) };
    }
    if (b0 & 3) != 0 {
        return ptr::null(); // compressed
    }
    let len = unsafe { *p.cast::<u32>() } >> 2;
    unsafe { *len_out = len.saturating_sub(4) };
    unsafe { p.add(4) }
}

pub(crate) unsafe fn sift_flip7_types_numeric_fits(scale: c_int, value: usize) -> bool {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.i[1] = scale as i64;
    c.u[0] = value as u64;
    unsafe { ty_op_quiet(2, &mut c) && c.b[0] }
}

pub(crate) unsafe fn sift_flip7_types_numeric_is_nan(value: usize) -> bool {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.u[0] = value as u64;
    unsafe { ty_op_quiet(2, &mut c) && c.b[0] }
}

pub(crate) unsafe fn sift_flip7_types_numeric_is_special_or_scale(
    value: usize,
    expected_scale: c_int,
) -> bool {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.i[1] = expected_scale as i64;
    c.u[0] = value as u64;
    unsafe { ty_op_quiet(2, &mut c) && c.b[0] }
}

pub(crate) unsafe fn sift_flip7_types_numeric_key_slow(
    scale: c_int,
    value: usize,
    round: c_int,
) -> i64 {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.i[1] = scale as i64;
    c.i[2] = round as i64;
    c.u[0] = value as u64;
    if unsafe { ty_op_quiet(2, &mut c) } {
        c.i[3]
    } else {
        0
    }
}

pub(crate) unsafe fn sift_flip7_types_key_numeric(scale: c_int, key: i64) -> usize {
    let mut c = CpgCall::default();
    c.i[0] = 4;
    c.i[1] = scale as i64;
    c.i[2] = key;
    if unsafe { ty_op_quiet(2, &mut c) } {
        c.u[1] as usize
    } else {
        0
    }
}

pub(crate) unsafe fn sift_flip7_types_numeric_wide_key(
    scale: c_int,
    value: usize,
    round: c_int,
    hi: *mut i64,
    lo: *mut i64,
) -> c_int {
    let mut c = CpgCall::default();
    c.i[0] = 5;
    c.i[1] = scale as i64;
    c.i[2] = round as i64;
    c.u[0] = value as u64;
    if !unsafe { ty_op_quiet(2, &mut c) } || c.p[0].is_null() {
        return 2;
    }
    let txt = c.p[0].cast::<c_char>();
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
        *lo = val.lo as i64;
    }
    match st {
        0 => 0,
        1 => 1,
        -1 => -1,
        _ => 2,
    }
}

pub(crate) unsafe fn sift_flip7_types_w128_numeric(hi: i64, lo: i64, scale: c_int) -> usize {
    let w = SiftW128C { lo: lo as u64, hi };
    let v = w.to_i128();
    if (0..=18).contains(&scale) && v == i128::from(v as i64) {
        return unsafe { sift_flip7_types_key_numeric(scale, v as i64) };
    }
    let mut txt = [0 as c_char; 96];
    unsafe { sift_col_w128_to_decimal(w, scale, txt.as_mut_ptr()) };
    let mut c = CpgCall::default();
    c.i[0] = 6;
    c.p[0] = txt.as_mut_ptr().cast();
    if unsafe { ty_op_quiet(2, &mut c) } {
        c.u[1] as usize
    } else {
        0
    }
}

pub(crate) unsafe fn sift_flip7_types_numeric_image(
    value: usize,
    len: *mut u32,
    dscale: *mut i32,
) -> *mut u8 {
    let mut c = CpgCall::default();
    c.i[0] = 7;
    c.u[0] = value as u64;
    if !unsafe { ty_op_quiet(2, &mut c) } || c.p[0].is_null() {
        return ptr::null_mut();
    }
    let txt = c.p[0].cast::<c_char>();
    let tlen = unsafe { core::ffi::CStr::from_ptr(txt) }.to_bytes().len();
    let max_len = tlen + 16;
    let mut img = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    let ok = unsafe {
        sift_cpg_palloc(
            sift_cpg_mcxt_current().cast(),
            max_len,
            false,
            &mut img,
            &mut eb,
        )
    } == SiftStatus::Ok;
    if !ok {
        unsafe { sift_cpg_pfree(txt.cast()) };
        return ptr::null_mut();
    }
    let mut dsc = 0i32;
    let n = unsafe { sift_col_numimg_from_text(txt, img.cast(), &mut dsc) };
    unsafe { sift_cpg_pfree(txt.cast()) };
    unsafe {
        *len = n;
        *dscale = dsc;
    }
    img.cast()
}

pub(crate) unsafe fn sift_flip7_types_nan_numeric() -> usize {
    let mut c = CpgCall::default();
    c.i[0] = 6;
    c.p[0] = c"NaN".as_ptr().cast_mut().cast();
    if unsafe { ty_op_quiet(2, &mut c) } {
        c.u[1] as usize
    } else {
        0
    }
}

pub(crate) unsafe fn sift_flip7_types_numeric_datum_detoast(
    d: usize,
    out_ptr: *mut *const c_char,
    out_len: *mut u32,
) -> usize {
    let mut c = CpgCall::default();
    c.i[0] = 9;
    c.u[0] = d as u64;
    let _ = unsafe { ty_op_quiet(2, &mut c) };
    unsafe {
        *out_ptr = c.p[0].cast();
        *out_len = c.u[1] as u32;
    }
    c.u[2] as usize
}

pub(crate) unsafe fn sift_flip7_types_numeric_wide_datum(
    d: usize,
    scale: c_int,
    hi: *mut i64,
    lo: *mut i64,
) -> bool {
    if unsafe { sift_flip7_types_numeric_is_nan(d) } {
        return false;
    }
    let mut c = CpgCall::default();
    c.i[0] = 7;
    c.u[0] = d as u64;
    c.b[0] = true;
    if !unsafe { ty_op_quiet(2, &mut c) } || c.p[0].is_null() {
        return false;
    }
    let txt = c.p[0].cast::<c_char>();
    let nscale = c.i[1] as c_int;
    let mut wv = SiftW128C::default();
    let ok = nscale == scale && unsafe { sift_col_decimal_to_w128(txt, scale, &mut wv) } == 0;
    unsafe { sift_cpg_pfree(txt.cast()) };
    if ok {
        unsafe {
            *hi = wv.hi;
            *lo = wv.lo as i64;
        }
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
            let mut c = CpgCall::default();
            c.i[0] = 3;
            c.i[1] = scale as i64;
            c.i[2] = round as i64;
            c.u[0] = value as u64;
            let st = sift_cm_types_op(2, &mut c, eb);
            if st == SiftStatus::Ok {
                *out = c.i[3];
            }
            st
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_image_numeric(img: *const u8, len: u32, dscale: i32) -> usize {
    let mut txt = [0 as c_char; 16384];
    if unsafe { sift_col_numimg_to_text(img, len, dscale, txt.as_mut_ptr(), txt.len() as u32) } == 0
    {
        unsafe {
            pg_rs_call_out(ptr::null_mut(), 0usize, |_out, eb| {
                let mut c = CpgCall::default();
                c.i[0] = 8;
                c.u[0] = len as u64;
                sift_cm_types_op(2, &mut c, eb)
            })
        };
    }
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0usize, |out, eb| {
            let mut c = CpgCall::default();
            c.i[0] = 6;
            c.p[0] = txt.as_mut_ptr().cast();
            let st = sift_cm_types_op(2, &mut c, eb);
            if st == SiftStatus::Ok {
                *out = c.u[1] as usize;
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
    let mut seg_mcxt: *mut HostMemCtx = ptr::null_mut();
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

pub(crate) unsafe fn sift_flip7_types_interval_to_lanes(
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
        *lo = total as u64 as i64;
        *md = ((month as i64) << 32) | ((day as u32) as i64);
    }
}

pub(crate) unsafe fn sift_flip7_types_lanes_to_interval(
    hi: i64,
    lo: i64,
    md: i64,
    time: *mut i64,
    day: *mut i32,
    month: *mut i32,
) {
    let total = ((hi as i128) << 64) | ((lo as u64) as i128);
    let m = (md >> 32) as i32;
    let d = (md as u32) as i32;
    let t = total - ((d as i128) + (m as i128) * 30) * USECS_PER_DAY_I128;
    unsafe {
        *time = t as i64;
        *day = d;
        *month = m;
    }
}

pub(crate) unsafe fn sift_flip7_types_datum_to_values(
    def: *const SiftColDef,
    attlen: i16,
    attbyval: bool,
    d: usize,
    name: bool,
    v: *mut SiftColValue,
) {
    let ty = unsafe { (*def).col_type };
    let val = unsafe { &mut *v };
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
            val.v.f = f32::from_bits(d as u32) as f64;
            return;
        }
        SIFT_COLT_BYTEA | SIFT_COLT_VARLENA | SIFT_COLT_INTERVAL | SIFT_COLT_OTHER => {}
        _ => {
            if name {
                val.v.s = d as *const c_char;
                val.len = unsafe { core::ffi::CStr::from_ptr(val.v.s) }
                    .to_bytes()
                    .len() as u32;
                return;
            }
            let mut c = CpgCall::default();
            c.i[0] = 0;
            c.u[0] = d as u64;
            let mut eb = SiftErrBuf::default();
            if unsafe { cm_op(14, &mut c, &mut eb) } == SiftStatus::Ok {
                val.v.s = c.p[0].cast();
                val.len = c.i[1] as u32;
            }
            return;
        }
    }
    let mut c = CpgCall::default();
    c.p[0] = def as *mut c_void;
    c.i[0] = attlen as i64;
    c.b[0] = attbyval;
    c.u[0] = d as u64;
    c.b[1] = name;
    c.p[1] = v.cast();
    let _ = unsafe { ty_op_quiet(3, &mut c) };
}
