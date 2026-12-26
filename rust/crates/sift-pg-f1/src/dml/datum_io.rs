//! Pure Rust Format 1 datum <-> column value conversion (`image_of_rs`,
//! `image_datum_rs`, `value_out_rs`, `row_in_rs`, `att_store_rs`), replacing
//! the 135-line C helpers formerly in `table_f1_pg_slots.c`.

use crate::abi::consts::UUID_LEN;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::col::{
    SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLT_NUMERIC,
    SIFT_COLTAG_UNKNOWN,
};
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::{BPCHAROID, NUMERICOID, UUIDOID};
use sift_host::SiftError;

use crate::dml::c_prims::{col_off, f1_stor_b, f1_tup, rd_at, wr_at};
use crate::dml::leaf::CSiftTblLayout;
use crate::host::{sift_col_leaf_store, sift_col_numeric_scale};
use crate::table::common::pg_alloc_in;
use sift_pg_col::types_host::sift_flip7_types_key_numeric;

const SIFT_F4_PAYLOAD_SHIFT: u32 = 29;
const VEC_I_OFF: usize = 8;
const VEC_F_OFF: usize = 16;
const VEC_CODES_OFF: usize = 24;
const DICT_OFF_OFF: usize = 8;
const DICT_BYTES_OFF: usize = 16;
const VAL_LEN_OFF: usize = 8;

#[inline]
pub(crate) fn sift_f4_wide_rs(f: f32) -> f64 {
    if !f.is_nan() {
        return f64::from(f);
    }
    let b = f.to_bits();
    let w = (u64::from(b >> 31) << 63)
        | 0x7FF0_0000_0000_0000u64
        | (u64::from(b & 0x7F_FFFF) << SIFT_F4_PAYLOAD_SHIFT);
    f64::from_bits(w)
}

#[inline]
pub(crate) fn sift_f4_narrow_rs(d: f64) -> f32 {
    if !d.is_nan() {
        return d as f32;
    }
    let w = d.to_bits();
    let mut b = (((w >> 63) as u32) << 31)
        | 0x7F80_0000u32
        | (((w >> SIFT_F4_PAYLOAD_SHIFT) as u32) & 0x7F_FFFF);
    if (b & 0x7F_FFFF) == 0 {
        b |= 0x40_0000;
    }
    f32::from_bits(b)
}

#[inline]
fn f8_key_rs(f: f64) -> i64 {
    let b = if f.is_nan() {
        0x7FF8_0000_0000_0000u64
    } else {
        f.to_bits()
    };
    (b ^ (((b as i64) >> 63) as u64 >> 1)) as i64
}

#[inline]
fn f8_from_key_rs(k: i64) -> f64 {
    let u = k as u64;
    f64::from_bits(u ^ (((u as i64) >> 63) as u64 >> 1))
}

#[inline]
pub(crate) fn att_store_rs(
    att_ptr: *const c_void,
    base_typid: u32,
    attbyval: bool,
    attlen: i16,
) -> (u8, u8) {
    let mut scale = 0u8;
    if base_typid == NUMERICOID {
        let ok = unsafe { sift_col_numeric_scale(att_ptr, &mut scale) };
        return (if ok { SIFT_COLS_INT } else { SIFT_COLS_VAR }, scale);
    }
    if base_typid == BPCHAROID || base_typid == UUIDOID {
        return (SIFT_COLS_STR, 0);
    }
    let mut store: c_int = 0;
    if unsafe { sift_col_leaf_store(base_typid, &mut store) } {
        return (store as u8, 0);
    }
    let st = if attbyval && matches!(attlen, 1 | 2 | 4 | 8) {
        SIFT_COLS_INT
    } else {
        SIFT_COLS_VAR
    };
    (st, 0)
}

#[inline]
pub(crate) fn image_datum_rs(
    attbyval: bool,
    attlen: i16,
    p: *const u8,
    len: u32,
) -> Result<u64, SiftError> {
    if !attbyval {
        let sz = (len as usize).max(size_of::<usize>());
        let c = pg_alloc_in(ptr::null_mut(), sz, false)?.cast::<u8>();
        if len > 0 {
            unsafe { ptr::copy_nonoverlapping(p, c, len as usize) };
        }
        return Ok(c as usize as u64);
    }
    let mut buf = [0u8; 8];
    let n = (len as usize).min(8);
    if n > 0 {
        unsafe { ptr::copy_nonoverlapping(p, buf.as_mut_ptr(), n) };
    }
    Ok(match attlen {
        1 => u64::from(buf[0]),
        2 => u64::from(u16::from_ne_bytes([buf[0], buf[1]])),
        4 => u64::from(u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]])),
        _ => u64::from_ne_bytes(buf),
    })
}

fn image_of_rs(
    desc: *mut c_void,
    attno: c_int,
    attbyval: bool,
    attlen: i16,
    d: u64,
) -> Result<(*const u8, u32), SiftError> {
    if attbyval {
        let b = pg_alloc_in(ptr::null_mut(), size_of::<usize>(), false)?.cast::<u8>();
        let bytes = d.to_ne_bytes();
        let n = (attlen.max(0) as usize).min(8);
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), b, n) };
        return Ok((b.cast_const(), attlen as u32));
    }
    if attlen > 0 {
        return Ok((d as usize as *const u8, attlen as u32));
    }
    let det = f1_tup(48, &[desc], &[d], i64::from(attno), 4)?;
    Ok((det.u[0] as usize as *const u8, det.u[1] as u32))
}

pub(crate) fn value_out_rs(
    desc: *mut c_void,
    attno: c_int,
    def: *const c_void,
    vec: *const c_void,
    idx: u32,
) -> Result<u64, SiftError> {
    let ai = f1_tup(13, &[desc], &[], i64::from(attno), 0)?;
    let attlen = ai.u[3] as i16;
    let attbyval = ai.u[4] != 0;
    let base_oid = ai.u[5] as u32;
    let store: u8 = unsafe { rd_at(def, col_off::DEF_STORE) };
    let dtype: u8 = unsafe { rd_at(def, col_off::DEF_TYPE) };
    let scale: u8 = unsafe { rd_at(def, col_off::DEF_SCALE) };
    let i = idx as usize;
    match store {
        SIFT_COLS_INT => {
            let iv: i64 = unsafe { *rd_at::<*const i64>(vec, VEC_I_OFF).add(i) };
            if dtype == SIFT_COLT_NUMERIC {
                return Ok(unsafe { sift_flip7_types_key_numeric(c_int::from(scale), iv) } as u64);
            }
            Ok(match attlen {
                1 => (iv as i8 as u8) as u64,
                2 => (iv as i16 as u16) as u64,
                4 => (iv as i32 as u32) as u64,
                _ => iv as u64,
            })
        }
        SIFT_COLS_F4 => {
            let fv: f64 = unsafe { *rd_at::<*const f64>(vec, VEC_F_OFF).add(i) };
            Ok(u64::from(sift_f4_narrow_rs(fv).to_bits()))
        }
        SIFT_COLS_F8 => {
            let fv: f64 = unsafe { *rd_at::<*const f64>(vec, VEC_F_OFF).add(i) };
            Ok(fv.to_bits())
        }
        SIFT_COLS_STR => {
            let codes: *const u32 = unsafe { rd_at(vec, VEC_CODES_OFF) };
            let code = unsafe { *codes.add(i) } as usize;
            let dict: *const c_void = unsafe { rd_at(vec, col_off::COLUMN_VECTOR_DICT_OFFSET) };
            let offs: *const u32 = unsafe { rd_at(dict, DICT_OFF_OFF) };
            let bytes: *const u8 = unsafe { rd_at(dict, DICT_BYTES_OFF) };
            let o0 = unsafe { *offs.add(code) } as usize;
            let o1 = unsafe { *offs.add(code + 1) } as usize;
            let sp = unsafe { bytes.add(o0) };
            if base_oid == UUIDOID {
                return image_datum_rs(attbyval, attlen, sp, UUID_LEN as u32);
            }
            let len = o1 - o0;
            let total = 4 + len;
            let t = pg_alloc_in(ptr::null_mut(), total, false)?.cast::<u8>();
            unsafe {
                ptr::write(t.cast::<u32>(), (total as u32) << 2);
                if len > 0 {
                    ptr::copy_nonoverlapping(sp, t.add(4), len);
                }
            }
            Ok(t as usize as u64)
        }
        _ => {
            let voff: *const u64 = unsafe { rd_at(vec, col_off::VEC_VOFF) };
            let vbytes: *const u8 = unsafe { rd_at(vec, col_off::VEC_VBYTES) };
            let o0 = unsafe { *voff.add(i) } as usize;
            let o1 = unsafe { *voff.add(i + 1) } as usize;
            image_datum_rs(
                attbyval,
                attlen,
                unsafe { vbytes.add(o0) },
                (o1 - o0) as u32,
            )
        }
    }
}

pub(crate) fn row_in_rs(
    l: *const CSiftTblLayout,
    desc: *mut c_void,
    tid: CItemPointerData,
    values: *const usize,
    isnull: *const bool,
    row: *mut c_void,
) -> Result<(), SiftError> {
    let lr = unsafe { &*l };
    let ncols = unsafe { rd_at::<c_int>(lr.schema, col_off::SCHEMA_NCOLS) };
    let nc = ncols.max(0) as usize;
    let val_arr = pg_alloc_in(ptr::null_mut(), nc.max(1) * col_off::VAL_SIZE, true)?.cast::<u8>();
    let elem_arr = pg_alloc_in(ptr::null_mut(), nc.max(1) * size_of::<*mut c_void>(), true)?;
    unsafe {
        wr_at(row, col_off::ROW_TID, tid);
        wr_at(row, 8, ncols);
        wr_at(row, col_off::ROW_VAL, val_arr);
        wr_at(row, col_off::ROW_ELEM, elem_arr);
    }
    let cols: *const u8 = unsafe { rd_at(lr.schema, col_off::SCHEMA_COLS) };
    let mut exc: Vec<u8> = Vec::new();
    for a in 1..=lr.natts {
        let leaf_i = unsafe { *lr.leaf.add(a as usize) };
        if leaf_i < 0 {
            continue;
        }
        let v_p = unsafe {
            val_arr
                .add((leaf_i as usize) * col_off::VAL_SIZE)
                .cast::<c_void>()
        };
        if unsafe { *isnull.add((a - 1) as usize) } {
            unsafe { wr_at::<bool>(v_p, col_off::VAL_ISNULL, true) };
            continue;
        }
        let def = unsafe {
            cols.add((leaf_i as usize) * col_off::DEF_SIZE)
                .cast::<c_void>()
        };
        let store: u8 = unsafe { rd_at(def, col_off::DEF_STORE) };
        let dtype: u8 = unsafe { rd_at(def, col_off::DEF_TYPE) };
        let scale: u8 = unsafe { rd_at(def, col_off::DEF_SCALE) };
        let ai = f1_tup(13, &[desc], &[], i64::from(a), 0)?;
        let attlen = ai.u[3] as i16;
        let attbyval = ai.u[4] != 0;
        let base_oid = ai.u[5] as u32;
        let d = unsafe { *values.add((a - 1) as usize) } as u64;
        let mut fits = true;
        match store {
            SIFT_COLS_INT => {
                if dtype == SIFT_COLT_NUMERIC {
                    let nk = f1_tup(48, &[], &[d], i64::from(scale), 5)?;
                    if nk.u[0] == 0 {
                        fits = false;
                    } else {
                        unsafe { wr_at::<i64>(v_p, col_off::VAL_V, nk.u[1] as i64) };
                    }
                } else {
                    let iv: i64 = match attlen {
                        1 => (d as u8 as i8) as i64,
                        2 => (d as u16 as i16) as i64,
                        4 => (d as u32 as i32) as i64,
                        _ => d as i64,
                    };
                    unsafe { wr_at::<i64>(v_p, col_off::VAL_V, iv) };
                }
            }
            SIFT_COLS_F4 | SIFT_COLS_F8 => {
                let fv = if store == SIFT_COLS_F4 {
                    sift_f4_wide_rs(f32::from_bits(d as u32))
                } else {
                    f64::from_bits(d)
                };
                unsafe { wr_at::<f64>(v_p, col_off::VAL_V, fv) };
                let rt = f8_from_key_rs(f8_key_rs(fv));
                fits = fv.to_bits() == rt.to_bits();
            }
            SIFT_COLS_STR => {
                if base_oid == UUIDOID {
                    unsafe {
                        wr_at::<u64>(v_p, col_off::VAL_V, d);
                        wr_at::<u32>(v_p, VAL_LEN_OFF, UUID_LEN as u32);
                    }
                } else {
                    let td = f1_tup(48, &[], &[d], 0, 3)?;
                    unsafe {
                        wr_at::<u64>(v_p, col_off::VAL_V, td.u[0]);
                        wr_at::<u32>(v_p, VAL_LEN_OFF, td.u[1] as u32);
                    }
                }
            }
            _ => {
                let (sp, slen) = image_of_rs(desc, a, attbyval, attlen, d)?;
                unsafe {
                    wr_at::<*const u8>(v_p, col_off::VAL_V, sp);
                    wr_at::<u32>(v_p, VAL_LEN_OFF, slen);
                }
            }
        }
        if !fits {
            let (sp, slen) = image_of_rs(desc, a, attbyval, attlen, d)?;
            unsafe {
                wr_at::<bool>(v_p, col_off::VAL_ISNULL, true);
                wr_at::<bool>(v_p, col_off::VAL_OVERFLOW, true);
                wr_at::<u8>(v_p, col_off::VAL_TAG, SIFT_COLTAG_UNKNOWN);
                wr_at::<u32>(v_p, VAL_LEN_OFF, slen);
            }
            exc.extend_from_slice(&(a as u16).to_ne_bytes());
            exc.extend_from_slice(&slen.to_ne_bytes());
            if slen > 0 {
                exc.extend_from_slice(unsafe { core::slice::from_raw_parts(sp, slen as usize) });
            }
        }
    }
    if !lr.shred.is_null() {
        let _ = f1_stor_b(
            76,
            &[
                lr.shred,
                values.cast_mut().cast(),
                isnull.cast_mut().cast(),
                row,
                lr.first.cast(),
            ],
            &[],
            0,
        )?;
    }
    let exc_v = unsafe {
        val_arr
            .add((lr.exc as usize) * col_off::VAL_SIZE)
            .cast::<c_void>()
    };
    if exc.is_empty() {
        unsafe { wr_at::<bool>(exc_v, col_off::VAL_ISNULL, true) };
    } else {
        let ep = pg_alloc_in(ptr::null_mut(), exc.len(), false)?.cast::<u8>();
        unsafe {
            ptr::copy_nonoverlapping(exc.as_ptr(), ep, exc.len());
            wr_at::<*const u8>(exc_v, col_off::VAL_V, ep);
            wr_at::<u32>(exc_v, VAL_LEN_OFF, exc.len() as u32);
        }
    }
    Ok(())
}
