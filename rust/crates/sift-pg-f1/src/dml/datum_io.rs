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

use crate::dml::c_prims::{col_off, rd_at, wr_at};
use crate::dml::leaf::CSiftTblLayout;
use crate::host::{sift_col_leaf_store, sift_col_numeric_scale};
use crate::table::common::pg_alloc_in;
use sift_pg_col::types_host::sift_flip7_types_key_numeric;

use sift_pg_base::pg::float4::{narrow, wide};

const VEC_I_OFF: usize = 8;
const VEC_F_OFF: usize = 16;
const VEC_CODES_OFF: usize = 24;
const DICT_OFF_OFF: usize = 8;
const DICT_BYTES_OFF: usize = 16;
const VAL_LEN_OFF: usize = 8;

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

fn image_of_rs(attbyval: bool, attlen: i16, d: u64) -> Result<(*const u8, u32), SiftError> {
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
    let det = crate::table::f2::pg::packed_value(d as usize)?;
    Ok((det.data as *const u8, (det.length as u32)))
}

pub(crate) fn value_out_rs(
    desc: *mut c_void,
    attno: c_int,
    def: *const c_void,
    vec: *const c_void,
    idx: u32,
) -> Result<u64, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let ai = crate::table::f2::leaf_fast::tuple_attr(i64::from(attno), desc)?;
        let attlen = ai.length as i16;
        let attbyval = ai.byval != 0;
        let base_oid = ai.base as u32;
        let store: u8 = rd_at(def, col_off::DEF_STORE);
        let dtype: u8 = rd_at(def, col_off::DEF_TYPE);
        let scale: u8 = rd_at(def, col_off::DEF_SCALE);
        let i = idx as usize;
        match store {
            SIFT_COLS_INT => {
                let iv: i64 = { *rd_at::<*const i64>(vec, VEC_I_OFF).add(i) };
                if dtype == SIFT_COLT_NUMERIC {
                    return Ok(sift_flip7_types_key_numeric(c_int::from(scale), iv) as u64);
                }
                Ok(match attlen {
                    1 => (iv as i8 as u8) as u64,
                    2 => (iv as i16 as u16) as u64,
                    4 => (iv as i32 as u32) as u64,
                    _ => iv as u64,
                })
            }
            SIFT_COLS_F4 => {
                let fv: f64 = { *rd_at::<*const f64>(vec, VEC_F_OFF).add(i) };
                Ok(u64::from(narrow(fv).to_bits()))
            }
            SIFT_COLS_F8 => {
                let fv: f64 = { *rd_at::<*const f64>(vec, VEC_F_OFF).add(i) };
                Ok(fv.to_bits())
            }
            SIFT_COLS_STR => {
                let codes: *const u32 = rd_at(vec, VEC_CODES_OFF);
                let code = (*codes.add(i)) as usize;
                let dict: *const c_void = rd_at(vec, col_off::COLUMN_VECTOR_DICT_OFFSET);
                let offs: *const u32 = rd_at(dict, DICT_OFF_OFF);
                let bytes: *const u8 = rd_at(dict, DICT_BYTES_OFF);
                let o0 = (*offs.add(code)) as usize;
                let o1 = (*offs.add(code + 1)) as usize;
                let sp = bytes.add(o0);
                if base_oid == UUIDOID {
                    return image_datum_rs(attbyval, attlen, sp, UUID_LEN as u32);
                }
                let len = o1 - o0;
                let total = 4 + len;
                let t = pg_alloc_in(ptr::null_mut(), total, false)?.cast::<u8>();

                ptr::write(t.cast::<u32>(), (total as u32) << 2);
                if len > 0 {
                    ptr::copy_nonoverlapping(sp, t.add(4), len);
                }

                Ok(t as usize as u64)
            }
            _ => {
                let voff: *const u64 = rd_at(vec, col_off::VEC_VOFF);
                let vbytes: *const u8 = rd_at(vec, col_off::VEC_VBYTES);
                let o0 = (*voff.add(i)) as usize;
                let o1 = (*voff.add(i + 1)) as usize;
                image_datum_rs(attbyval, attlen, vbytes.add(o0), (o1 - o0) as u32)
            }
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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let lr = &*l;
        let ncols = rd_at::<c_int>(lr.schema, col_off::SCHEMA_NCOLS);
        let nc = ncols.max(0) as usize;
        let val_arr =
            pg_alloc_in(ptr::null_mut(), nc.max(1) * col_off::VAL_SIZE, true)?.cast::<u8>();
        let elem_arr = pg_alloc_in(ptr::null_mut(), nc.max(1) * size_of::<*mut c_void>(), true)?;

        wr_at(row, col_off::ROW_TID, tid);
        wr_at(row, 8, ncols);
        wr_at(row, col_off::ROW_VAL, val_arr);
        wr_at(row, col_off::ROW_ELEM, elem_arr);

        let cols: *const u8 = rd_at(lr.schema, col_off::SCHEMA_COLS);
        let mut exc: Vec<u8> = Vec::new();
        for a in 1..=lr.natts {
            let leaf_i = *lr.leaf.add(a as usize);
            if leaf_i < 0 {
                continue;
            }
            let v_p = val_arr
                .add((leaf_i as usize) * col_off::VAL_SIZE)
                .cast::<c_void>();
            if *isnull.add((a - 1) as usize) {
                wr_at::<bool>(v_p, col_off::VAL_ISNULL, true);
                continue;
            }
            let def = cols
                .add((leaf_i as usize) * col_off::DEF_SIZE)
                .cast::<c_void>();
            let store: u8 = rd_at(def, col_off::DEF_STORE);
            let dtype: u8 = rd_at(def, col_off::DEF_TYPE);
            let scale: u8 = rd_at(def, col_off::DEF_SCALE);
            let ai = crate::table::f2::leaf_fast::tuple_attr(i64::from(a), desc)?;
            let attlen = ai.length as i16;
            let attbyval = ai.byval != 0;
            let base_oid = ai.base as u32;
            let d = (*values.add((a - 1) as usize)) as u64;
            let mut fits = true;
            match store {
                SIFT_COLS_INT => {
                    if dtype == SIFT_COLT_NUMERIC {
                        let nk = crate::table::f2::pg::finite_key(d as usize, scale as i32)?;
                        if !nk.ok {
                            fits = false;
                        } else {
                            wr_at::<i64>(v_p, col_off::VAL_V, nk.key);
                        }
                    } else {
                        let iv: i64 = match attlen {
                            1 => (d as u8 as i8) as i64,
                            2 => (d as u16 as i16) as i64,
                            4 => (d as u32 as i32) as i64,
                            _ => d as i64,
                        };
                        wr_at::<i64>(v_p, col_off::VAL_V, iv);
                    }
                }
                SIFT_COLS_F4 | SIFT_COLS_F8 => {
                    let fv = if store == SIFT_COLS_F4 {
                        wide(f32::from_bits(d as u32))
                    } else {
                        f64::from_bits(d)
                    };
                    wr_at::<f64>(v_p, col_off::VAL_V, fv);
                    let rt = f8_from_key_rs(f8_key_rs(fv));
                    fits = fv.to_bits() == rt.to_bits();
                }
                SIFT_COLS_STR => {
                    if base_oid == UUIDOID {
                        wr_at::<u64>(v_p, col_off::VAL_V, d);
                        wr_at::<u32>(v_p, VAL_LEN_OFF, UUID_LEN as u32);
                    } else {
                        let td = crate::table::f2::pg::packed_data(d as usize)?;

                        wr_at::<u64>(v_p, col_off::VAL_V, td.data as usize as u64);
                        wr_at::<u32>(v_p, VAL_LEN_OFF, td.length as u32);
                    }
                }
                _ => {
                    let (sp, slen) = image_of_rs(attbyval, attlen, d)?;
                    {
                        wr_at::<*const u8>(v_p, col_off::VAL_V, sp);
                        wr_at::<u32>(v_p, VAL_LEN_OFF, slen);
                    }
                }
            }
            if !fits {
                let (sp, slen) = image_of_rs(attbyval, attlen, d)?;

                wr_at::<bool>(v_p, col_off::VAL_ISNULL, true);
                wr_at::<bool>(v_p, col_off::VAL_OVERFLOW, true);
                wr_at::<u8>(v_p, col_off::VAL_TAG, SIFT_COLTAG_UNKNOWN);
                wr_at::<u32>(v_p, VAL_LEN_OFF, slen);

                exc.extend_from_slice(&(a as u16).to_ne_bytes());
                exc.extend_from_slice(&slen.to_ne_bytes());
                if slen > 0 {
                    exc.extend_from_slice(core::slice::from_raw_parts(sp, slen as usize));
                }
            }
        }
        if !lr.shred.is_null() {
            crate::table::f2::pg::shred_row(
                lr.shred,
                values.cast_mut().cast(),
                isnull.cast_mut().cast(),
                row,
                lr.first.cast(),
            )?;
        }
        let exc_v = val_arr
            .add((lr.exc as usize) * col_off::VAL_SIZE)
            .cast::<c_void>();
        if exc.is_empty() {
            wr_at::<bool>(exc_v, col_off::VAL_ISNULL, true);
        } else {
            let ep = pg_alloc_in(ptr::null_mut(), exc.len(), false)?.cast::<u8>();
            {
                sift_pg_base::guard::write_slice(ep, exc.as_ref());
                wr_at::<*const u8>(exc_v, col_off::VAL_V, ep);
                wr_at::<u32>(exc_v, VAL_LEN_OFF, exc.len() as u32);
            }
        }
        Ok(())
    }
}
