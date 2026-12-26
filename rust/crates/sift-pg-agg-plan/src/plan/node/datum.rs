//! Live C-ABI cutover for `src/agg/datum.h` (replaces `src/host_pg/agg_exec_datum.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_agg_vexpr::agg_root::{mask_has_nan_overlap, numeric_words_to_pg_digits};
use sift_agg_vexpr::datum_ops::{
    agg_result_vec_type, agg_type_is_generic, agg_type_is_native, agg_vec_type_of,
};
use sift_host::SiftError;

use super::{
    BOOLOID, BYTEAOID, CSiftInterval16, CoreAArgs, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID,
    INT8OID, NUMERICOID, SAGG_C_TEXT, SVD_EXTRACT, SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64,
    SVEC_I32, SVEC_I64, SVEC_INTERVAL, SVEC_NUM64, SVEC_NUM128, SVEC_NUM256, SVEC_STRVIEW,
    SVEC_UUID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, agg_class, base_type, ca_op, pg_alloc_cx,
    rs_out, rs_void, text_bytes_equal,
};
use crate::hooks::sift_vx_strview;
use sift_abi::ffi::CSiftI128;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftStrView, CSiftVec};
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;

/// C-ABI mirror of `SiftUuid16` (`src/agg/vec.h`).
#[repr(C, align(16))]
#[derive(Copy, Clone)]
struct CSiftUuid16 {
    hi: u64,
    lo: u64,
}

/// C-ABI mirror of `SiftBatchIter` (`src/agg/batch.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftBatchIter {
    pub bs: *const CSiftBatchSel,
    pub i: u32,
    pub word: u32,
    pub bits: u64,
}

#[inline]
pub unsafe fn vec_nan_at(v: &CSiftVec, r: usize) -> bool {
    if v.nan.is_null() {
        return false;
    }
    // SAFETY: `v.nan` covers at least `(r >> 6) + 1` words when non-null.
    let w = unsafe { *v.nan.add(r >> 6) };
    ((w >> (r & 63)) & 1) != 0
}

#[inline]
pub const fn vec_cell_size(vt: u32) -> u32 {
    match vt {
        SVEC_BOOL => 1,
        SVEC_I32 | SVEC_DICT32 => 4,
        SVEC_I64 | SVEC_F64 | SVEC_NUM64 | SVEC_DATUM => 8,
        SVEC_NUM128 | SVEC_UUID | SVEC_STRVIEW | SVEC_INTERVAL => 16,
        SVEC_NUM256 => 32,
        _ => 8,
    }
}

#[inline]
fn f4_datum_wide(d: usize) -> f64 {
    f64::from(f32::from_bits(d as u32))
}

#[inline]
fn f4_datum(x: f64) -> usize {
    (x as f32).to_bits() as usize
}

fn numeric_scaled(lo: u64, hi: i64, scale: i32) -> Result<usize, SiftError> {
    let mut a = CoreAArgs::default();
    a.u[0] = lo;
    a.i[0] = hi;
    a.s[0] = scale;
    ca_op(1, &mut a)?;
    Ok(a.u[0] as usize)
}

fn cstring_text_datum(ptr: *const u8, len: u32) -> Result<usize, SiftError> {
    let a = super::ca_call_b(
        1,
        len,
        0,
        ptr.cast_mut().cast(),
        ptr::null_mut(),
        true,
        false,
    )?;
    Ok(a.u[0] as usize)
}

fn numeric_wire(digits: &[u16], weight: i32, sign: u16, scale: i32) -> Result<usize, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = digits.len() as u32;
    a.w[1] = weight as u16 as u32;
    a.w[2] = u32::from(sign);
    a.w[3] = scale as u16 as u32;
    a.s[0] = digits.len() as i32;
    a.p[0] = digits.as_ptr().cast_mut().cast();
    ca_op(2, &mut a)?;
    Ok(a.u[0] as usize)
}

fn datum_copy_cur(d: usize, byval: bool, typlen: i16) -> Result<usize, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 0;
    a.u[0] = d as u64;
    a.b[0] = byval;
    a.s[0] = i32::from(typlen);
    ca_op(3, &mut a)?;
    Ok(a.u[0] as usize)
}

pub fn toast_raw_size(d: usize) -> Result<usize, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 1;
    a.u[0] = d as u64;
    ca_op(3, &mut a)?;
    Ok(a.u[0] as usize)
}

fn detoast_packed(d: usize) -> Result<(*const u8, u32), SiftError> {
    let mut a = CoreAArgs::default();
    a.u[0] = d as u64;
    ca_op(4, &mut a)?;
    Ok((a.p[0].cast::<u8>(), a.w[0]))
}

pub fn datum_numeric_nan_res() -> Result<usize, SiftError> {
    numeric_wire(&[], 0, 0xC000, 0)
}

pub fn native_datum_res(v: &CSiftVec, r: u16, typid: u32, scale: i32) -> Result<usize, SiftError> {
    let idx = usize::from(r);
    match v.r#type {
        SVEC_BOOL | SVEC_I32 | SVEC_I64 => {
            // SAFETY: caller ensures `v.data` covers row `idx`.
            let x = unsafe { v.int_at(idx) };
            match typid {
                INT2OID => Ok((x as i16 as u16) as usize),
                INT4OID | DATEOID => Ok((x as i32 as u32) as usize),
                BOOLOID => Ok(usize::from(x != 0)),
                NUMERICOID => numeric_scaled(x as u64, if x < 0 { -1 } else { 0 }, scale),
                _ => Ok(x as usize),
            }
        }
        SVEC_F64 => {
            // SAFETY: `v.data` holds `f64` elements.
            let x = unsafe { *v.data.cast::<f64>().add(idx) };
            if typid == FLOAT4OID {
                Ok(f4_datum(x))
            } else {
                Ok(x.to_bits() as usize)
            }
        }
        SVEC_NUM64 => {
            // SAFETY: `v.data` holds `i64` elements.
            let x = unsafe { *v.data.cast::<i64>().add(idx) };
            numeric_scaled(x as u64, if x < 0 { -1 } else { 0 }, scale)
        }
        SVEC_NUM128 => {
            // SAFETY: `v.data` holds `CSiftI128` elements.
            let x = unsafe { *v.data.cast::<CSiftI128>().add(idx) };
            numeric_scaled(x.lo, x.hi, scale)
        }
        SVEC_STRVIEW => {
            // SAFETY: `v.data` holds `CSiftStrView` elements.
            let sv = unsafe { &*v.data.cast::<CSiftStrView>().add(idx) };
            // SAFETY: string view is valid for `sv.len` bytes.
            let bytes = unsafe { sv.as_bytes() };
            if typid == BYTEAOID {
                let total = 4 + bytes.len();
                let b = pg_alloc_cx(ptr::null_mut(), total, 4, false)?.cast::<u8>();
                let hdr = (total as u32) << 2;
                // SAFETY: `b` has `total >= 4` bytes aligned to 4.
                unsafe {
                    ptr::write(b.cast::<u32>(), hdr);
                    if !bytes.is_empty() {
                        ptr::copy_nonoverlapping(bytes.as_ptr(), b.add(4), bytes.len());
                    }
                }
                Ok(b as usize)
            } else {
                cstring_text_datum(bytes.as_ptr(), bytes.len() as u32)
            }
        }
        SVEC_UUID => {
            // SAFETY: `v.data` holds `CSiftUuid16` elements.
            let u = unsafe { *v.data.cast::<CSiftUuid16>().add(idx) };
            let out = pg_alloc_cx(ptr::null_mut(), 16, 4, false)?.cast::<u8>();
            let mut raw = [0u8; 16];
            raw[..8].copy_from_slice(&u.hi.to_be_bytes());
            raw[8..].copy_from_slice(&u.lo.to_be_bytes());
            // SAFETY: `out` has 16 writable bytes.
            unsafe { ptr::copy_nonoverlapping(raw.as_ptr(), out, 16) };
            Ok(out as usize)
        }
        SVEC_INTERVAL => {
            // SAFETY: `v.data` holds `CSiftInterval16` elements.
            let iv = unsafe { *v.data.cast::<CSiftInterval16>().add(idx) };
            let out = pg_alloc_cx(ptr::null_mut(), 16, 8, false)?.cast::<CSiftInterval16>();
            // SAFETY: `out` is aligned and sized for `CSiftInterval16`.
            unsafe { *out = iv };
            Ok(out as usize)
        }
        SVEC_DATUM => {
            // SAFETY: `v.data` holds `usize` Datums.
            Ok(unsafe { *v.data.cast::<usize>().add(idx) })
        }
        SVEC_DICT32 => {
            // SAFETY: `v.dict` is a valid `CSiftGranuleDict`, `v.data` holds `u32` codes.
            let d = unsafe { &*v.dict.cast::<CSiftGranuleDict>() };
            let code = unsafe { *v.data.cast::<u32>().add(idx) } as usize;
            let o0 = unsafe { *d.off.add(code) };
            let o1 = unsafe { *d.off.add(code + 1) };
            let p = unsafe { d.bytes.cast::<u8>().add(o0 as usize) };
            cstring_text_datum(p, o1 - o0)
        }
        _ => Err(SiftError::invariant(
            "a vector of a numeric product past 128 bits is not turned into datums",
        )),
    }
}

fn result_put_res(typid: u32, data: *mut c_void, r: u16, d: usize) -> Result<(), SiftError> {
    let idx = usize::from(r);
    match typid {
        INT2OID => {
            // SAFETY: caller provides `i64` lane array for integer outputs.
            unsafe { *data.cast::<i64>().add(idx) = i64::from(d as i16) };
        }
        INT4OID | DATEOID => {
            // SAFETY: caller provides `i64` lane array.
            unsafe { *data.cast::<i64>().add(idx) = i64::from(d as i32) };
        }
        BOOLOID => {
            // SAFETY: caller provides `i64` lane array.
            unsafe { *data.cast::<i64>().add(idx) = i64::from((d & 0xff) != 0) };
        }
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => {
            // SAFETY: caller provides `i64` lane array.
            unsafe { *data.cast::<i64>().add(idx) = d as i64 };
        }
        FLOAT4OID => {
            // SAFETY: caller provides `f64` lane array.
            unsafe { *data.cast::<f64>().add(idx) = f4_datum_wide(d) };
        }
        FLOAT8OID => {
            // SAFETY: caller provides `f64` lane array.
            unsafe { *data.cast::<f64>().add(idx) = f64::from_bits(d as u64) };
        }
        _ => {
            let (p, len) = detoast_packed(d)?;
            // SAFETY: `p` is valid for `len` bytes and `data` holds `CSiftStrView`.
            unsafe { *data.cast::<CSiftStrView>().add(idx) = sift_vx_strview(p, len) };
        }
    }
    Ok(())
}

/// Checks `sift_agg_type_native`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_type_native(typid: u32) -> bool {
    rs_out(|| type_native(typid))
}

pub(crate) fn type_native(typid: u32) -> Result<bool, SiftError> {
    let b = base_type(typid)?;
    Ok(agg_type_is_native(b, agg_class(b)))
}

/// Checks `sift_agg_type_generic`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_type_generic(typid: u32) -> bool {
    rs_out(|| type_generic(typid))
}

pub(crate) fn type_generic(typid: u32) -> Result<bool, SiftError> {
    let b = base_type(typid)?;
    Ok(agg_type_is_generic(b, agg_class(b)))
}

/// Checks `sift_agg_key_generic`.
///
/// # Safety
/// `s` and `c` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_key_generic(
    s: *const CSiftAggSpec,
    c: *const CSiftAggCol,
) -> bool {
    rs_out(|| {
        // SAFETY: caller guarantees valid `s` and `c`.
        let (spec, col) = unsafe { (&*s, &*c) };
        let b = base_type(col.typid)?;
        let text_by_coll = agg_class(b) == (SAGG_C_TEXT as i32)
            && col.collid != 0
            && !text_bytes_equal(col.collid)?;
        let is_gen = agg_type_is_generic(b, agg_class(b)) || text_by_coll;
        let is_extract =
            col.derive > 0 && spec.derive[(col.derive - 1) as usize].kind == SVD_EXTRACT;
        Ok(is_gen && !is_extract)
    })
}

/// Converts dictionary code at row `r` to PG `text` Datum (`sift_agg_dict_text`).
///
/// # Safety
/// `v` must be a valid `SVEC_DICT32` vector covering row `r`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_dict_text(v: *const CSiftVec, r: u16) -> usize {
    rs_out(|| {
        // SAFETY: caller guarantees `v` is a valid `SVEC_DICT32` vector.
        let vec = unsafe { &*v };
        let d = unsafe { &*vec.dict.cast::<CSiftGranuleDict>() };
        let code = unsafe { *vec.data.cast::<u32>().add(usize::from(r)) } as usize;
        let o0 = unsafe { *d.off.add(code) };
        let o1 = unsafe { *d.off.add(code + 1) };
        let p = unsafe { d.bytes.cast::<u8>().add(o0 as usize) };
        cstring_text_datum(p, o1 - o0)
    })
}

/// Converts row `r` of a native `SiftVec` to a PG `Datum` (`sift_agg_native_datum`).
///
/// # Safety
/// `v` must be a valid vector covering row `r`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_native_datum(
    v: *const CSiftVec,
    r: u16,
    typid: u32,
    scale: c_int,
) -> usize {
    rs_out(|| {
        // SAFETY: caller guarantees `v` is valid.
        native_datum_res(unsafe { &*v }, r, typid, scale)
    })
}

/// Builds a PG `Numeric` Datum from base-2^64 words (`sift_agg_numeric_from_words`).
///
/// # Safety
/// `words` must point to `nwords` readable `u64` words (`1 <= nwords <= 4`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_numeric_from_words(
    words: *const u64,
    nwords: c_int,
    negative: bool,
    scale: c_int,
) -> usize {
    rs_out(|| {
        // SAFETY: caller guarantees `words` covers `nwords` elements.
        let slice = unsafe { core::slice::from_raw_parts(words, nwords.clamp(0, 4) as usize) };
        let (digits, n, weight) = numeric_words_to_pg_digits(slice, scale);
        numeric_wire(
            &digits[..n],
            weight,
            if negative { 0x4000 } else { 0 },
            scale,
        )
    })
}

/// Returns PostgreSQL numeric NaN Datum (`sift_agg_numeric_nan`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_numeric_nan() -> usize {
    rs_out(datum_numeric_nan_res)
}

/// Raises `ERRCODE_FEATURE_NOT_SUPPORTED` if any active row of `v` is NaN (`sift_agg_refuse_nan`).
///
/// # Safety
/// `v` and `bs` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_refuse_nan(v: *const CSiftVec, bs: *const CSiftBatchSel) {
    rs_void(|| {
        // SAFETY: caller guarantees `v` and `bs` are valid.
        let (vec, sel) = unsafe { (&*v, &*bs) };
        let nw = usize::from(sel.n_raw).div_ceil(64);
        if !vec.nan.is_null() {
            // SAFETY: `vec.nan` has at least `nw` words.
            let nan = unsafe { core::slice::from_raw_parts(vec.nan, nw) };
            if mask_has_nan_overlap(nan, &sel.mask[..nw], sel.n_raw) {
                return Err(SiftError::unsupported(
                    "a numeric NaN cannot be used by this aggregate on the stored values",
                    "Run the statement with sift.enable_agg = off.",
                ));
            }
        }
        Ok(())
    });
}

/// Extracts row `r` of `v` into a Datum + `*isnull` (`sift_agg_vec_datum`).
///
/// # Safety
/// `v` and `isnull` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vec_datum(
    v: *const CSiftVec,
    r: u16,
    typid: u32,
    scale: c_int,
    isnull: *mut bool,
) -> usize {
    rs_out(|| {
        // SAFETY: caller guarantees valid `v` and `isnull`.
        let vec = unsafe { &*v };
        let idx = usize::from(r);
        let nan = unsafe { vec_nan_at(vec, idx) };
        let null = !nan && !unsafe { vec.valid_at(idx) };
        unsafe { *isnull = null };
        if null {
            return Ok(0);
        }
        if nan {
            datum_numeric_nan_res()
        } else {
            native_datum_res(vec, r, typid, scale)
        }
    })
}

/// Stores PG Datum `d` into row `n` of vector `v` (`sift_agg_vec_put_datum`).
///
/// # Safety
/// `v` must be a valid writable vector covering row `n`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vec_put_datum(v: *mut CSiftVec, n: u32, typid: u32, d: usize) {
    rs_void(|| {
        // SAFETY: caller guarantees `v` is valid.
        let vec = unsafe { &mut *v };
        let bt = base_type(typid)?;
        let idx = n as usize;
        match vec.r#type {
            SVEC_STRVIEW => {
                let cp = datum_copy_cur(d, false, -1)?;
                result_put_res(TEXTOID, vec.data, n as u16, cp)?;
            }
            SVEC_I32 => {
                let val = if bt == INT2OID {
                    i32::from(d as i16)
                } else {
                    d as i32
                };
                // SAFETY: `vec.data` holds `i32` lanes.
                unsafe { *vec.data.cast::<i32>().add(idx) = val };
            }
            SVEC_F64 => {
                let val = if bt == FLOAT4OID {
                    f4_datum_wide(d)
                } else {
                    f64::from_bits(d as u64)
                };
                // SAFETY: `vec.data` holds `f64` lanes.
                unsafe { *vec.data.cast::<f64>().add(idx) = val };
            }
            SVEC_BOOL => {
                // SAFETY: `vec.data` holds `u8` lanes.
                unsafe { *vec.data.cast::<u8>().add(idx) = u8::from((d & 0xff) != 0) };
            }
            SVEC_DATUM => {
                let cp = datum_copy_cur(d, vec.typbyval, vec.typlen)?;
                // SAFETY: `vec.data` holds `usize` lanes.
                unsafe { *vec.data.cast::<usize>().add(idx) = cp };
            }
            _ => {
                // SAFETY: `vec.data` holds `i64` lanes.
                unsafe { *vec.data.cast::<i64>().add(idx) = d as i64 };
            }
        }
        // SAFETY: `vec.valid` covers word `idx >> 6`.
        unsafe { *vec.valid.add(idx >> 6) |= 1u64 << (idx & 63) };
        Ok(())
    });
}

/// Returns vector type for `typid` (`sift_agg_vec_type_of`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_vec_type_of(typid: u32) -> u32 {
    rs_out(|| {
        let b = base_type(typid)?;
        Ok(agg_vec_type_of(b, agg_class(b)))
    })
}

/// Returns native result vector type for `typid` (`sift_agg_result_vec_type`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_result_vec_type(typid: u32) -> u32 {
    rs_out(|| {
        let b = base_type(typid)?;
        Ok(agg_result_vec_type(agg_class(b)))
    })
}

/// Writes PG expression result Datum `d` into native vector data array (`sift_agg_result_put`).
///
/// # Safety
/// `data` must point to a writable array of the appropriate element type covering row `r`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_result_put(typid: u32, data: *mut c_void, r: u16, d: usize) {
    rs_void(|| result_put_res(typid, data, r, d));
}
