//! Live C-ABI cutover replacing `src/col/granule/vec.c`.

pub mod layout;
#[allow(unused_imports)]
pub use layout::*;

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::granule_abi::{
    CChunk, CExcHeader, CGranuleDict, CGranuleView, SIFT_COL_PAD, SIFT_EXC_MASKED,
};
use crate::f2d_storage_ffi::granule_codes_ffi::sift_rs_cc_blob_u32;
use crate::flip3_f2_storage::codec_ffi::{sift_rs_cc_decode, sift_rs_cc_decode_range};
use crate::r3_f2_gp_ffi::granule_abi::{
    CArrayLayout, CGranVecCursor, CKeyPresentHdr, CSiftVec, CStrOwn, CVariantExcEntry,
    CVariantExcStream, SIFT_CENC_ALL_NULL, SIFT_CENC_ALP, SIFT_CENC_ALP_RD, SIFT_CENC_BOOL_BITS,
    SIFT_CENC_DICT_CODE, SIFT_CENC_FIXED16, SIFT_CENC_FLOAT_BSS, SIFT_CENC_FLOAT_RAW,
    SIFT_CENC_INT_CONST, SIFT_CENC_INT_DELTA, SIFT_CENC_INT_FOR, SIFT_CENC_INTERVAL16,
    SIFT_CENC_KEY_PRESENT, SIFT_CENC_LIST_LEN, SIFT_CENC_NUM64, SIFT_CENC_NUM128, SIFT_CENC_RLE,
    SIFT_CENC_STR_BLOCK, SIFT_CENC_STR_FSST, SIFT_CENC_STR_INLINE, SIFT_CENC_STR_PROMO,
    SIFT_CENC_STR_VIEW, SIFT_CENC_UUID16, SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_ELEMS,
    SIFT_CHUNK_HAS_OVERFLOW, SIFT_CHUNK_OWN_VALID, SIFT_ENC_KEY_ALL_ABSENT,
    SIFT_ENC_KEY_ALL_PRESENT, SIFT_ENC_KEY_ANY, SIFT_ENC_KEY_EQ_VALID, SIFT_KP_ARRAY16,
    SIFT_KP_BITMAP, SIFT_KP_NEG_ARRAY16, SIFT_MASK_ALL_ONE, SIFT_MASK_ALL_ZERO, SIFT_MASK_BITS,
    SIFT_VEC_ALIGN, SIFT_VEC_LEN, SIFT_VEC_PAD, SIFT_VEC_WORDS, SVEC_BOOL, SVEC_DICT32, SVEC_F64,
    SVEC_I32, SVEC_I64, SVEC_INTERVAL, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW, SVEC_UUID, cc_cap32,
    chunk_keyp, chunk_zeroed, exc_mask_bytes, sift_cc_close, sift_cc_rs_handle,
    sift_r3_mcxt_current, sift_r3_mcxt_switch, vec_cell_size, view_hdr_chunks, vstr_make,
};
use crate::r3_f2_gp_ffi::granule_dec_ffi::{
    chunk_cc_open_impl, chunk_close_impl, chunk_dict_impl, chunk_exc_mask_impl, chunk_f8_impl,
    chunk_ints_impl, chunk_open_impl, chunk_rank_advance_impl, chunk_release_strs_impl,
    chunk_row_valid, chunk_strs_own_impl, sift_str_own_free,
};
use crate::r3_f2_gp_ffi::{
    corrupt_err, err_from_buf, invalid_err, scope_alloc, scope_alloc_t, scope_free, unsupported_err,
};
use crate::simd_ffi::agg_kern::SiftStrView;

#[inline]
fn load_word(bits: *const u8, nbytes: u32, at: u32) -> u64 {
    let mut w = 0u64;
    if at < nbytes {
        let take = (nbytes - at).min(8) as usize;
        // SAFETY: `at + take <= nbytes`.
        unsafe {
            ptr::copy_nonoverlapping(
                bits.add(at as usize),
                (&mut w as *mut u64).cast::<u8>(),
                take,
            );
        }
    }
    w
}

fn bits_slice(bits: *const u8, nbytes: u32, from: c_int, n: c_int, words: *mut u64) {
    // SAFETY: `words` has `SIFT_VEC_WORDS` slots.
    unsafe { ptr::write_bytes(words, 0, SIFT_VEC_WORDS) };
    let mut w = 0;
    while w * 64 < n {
        let bit = (from + 64 * w) as u32;
        let sh = bit & 7;
        let lo = load_word(bits, nbytes, bit >> 3);
        let v = if sh == 0 {
            lo
        } else {
            (lo >> sh) | (load_word(bits, nbytes, (bit >> 3) + 8) << (64 - sh))
        };
        // SAFETY: `w < SIFT_VEC_WORDS`.
        unsafe { *words.add(w as usize) = v };
        w += 1;
    }
    if (n & 63) != 0 {
        // SAFETY: `(n >> 6) < SIFT_VEC_WORDS`.
        unsafe { *words.add((n >> 6) as usize) &= (1u64 << (n & 63)) - 1 };
    }
}

fn validity_slice(c: &CChunk, from: c_int, n: c_int, words: *mut u64) {
    // SAFETY: `c.ref_` is valid.
    let flags = unsafe { (*c.ref_).flags };
    if (flags & SIFT_CHUNK_ALL_NULL) != 0 {
        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
        unsafe { ptr::write_bytes(words, 0, SIFT_VEC_WORDS) };
    } else if c.validity.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::write_bytes(words, 0, SIFT_VEC_WORDS);
            ptr::write_bytes(words.cast::<u8>(), 0xFF, ((n >> 6) as usize) * 8);
            if (n & 63) != 0 {
                *words.add((n >> 6) as usize) = (1u64 << (n & 63)) - 1;
            }
        }
    } else {
        bits_slice(c.validity, ((c.nrows + 7) >> 3) as u32, from, n, words);
    }
}

#[inline]
fn word_bit(words: *const u64, i: usize) -> bool {
    // SAFETY: `i < SIFT_VEC_LEN`.
    let w = unsafe { *words.add(i >> 6) };
    ((w >> (i & 63)) & 1) != 0
}

#[inline]
fn want_enc(c: &CChunk, ok: bool) -> Result<(), SiftError> {
    if !ok {
        return Err(unsupported_err(
            format!(
                "sift: chunk encoding {} cannot be decoded to the vector type asked for",
                c.enc
            ),
            "The part was written by another pg_sift release: REINDEX the index.",
        ));
    }
    Ok(())
}

#[inline]
fn is_int_enc(enc: u16) -> bool {
    matches!(
        enc,
        SIFT_CENC_INT_FOR
            | SIFT_CENC_INT_DELTA
            | SIFT_CENC_INT_CONST
            | SIFT_CENC_RLE
            | SIFT_CENC_NUM64
            | SIFT_CENC_BOOL_BITS
            | SIFT_CENC_LIST_LEN
            | SIFT_CENC_KEY_PRESENT
            | SIFT_CENC_ALL_NULL
    )
}

#[inline]
fn is_f8_enc(enc: u16) -> bool {
    matches!(
        enc,
        SIFT_CENC_FLOAT_RAW
            | SIFT_CENC_ALP
            | SIFT_CENC_FLOAT_BSS
            | SIFT_CENC_ALP_RD
            | SIFT_CENC_ALL_NULL
    )
}

#[inline]
fn is_str_enc(enc: u16) -> bool {
    matches!(
        enc,
        SIFT_CENC_STR_INLINE
            | SIFT_CENC_STR_BLOCK
            | SIFT_CENC_STR_FSST
            | SIFT_CENC_DICT_CODE
            | SIFT_CENC_STR_VIEW
            | SIFT_CENC_UUID16
            | SIFT_CENC_NUM128
            | SIFT_CENC_INTERVAL16
            | SIFT_CENC_FIXED16
            | SIFT_CENC_STR_PROMO
            | SIFT_CENC_ALL_NULL
    )
}

#[inline]
fn load_be64(p: *const c_char) -> u64 {
    let mut b = [0u8; 8];
    // SAFETY: caller verified 16-byte string.
    unsafe { ptr::copy_nonoverlapping(p.cast::<u8>(), b.as_mut_ptr(), 8) };
    u64::from_be_bytes(b)
}

fn vec_cursor_open_impl(
    v: &CGranuleView,
    col: c_int,
    vtype: c_int,
    cur: &mut CGranVecCursor,
) -> Result<(), SiftError> {
    // SAFETY: zero-initialize `cur`.
    unsafe { ptr::write_bytes(cur as *mut CGranVecCursor, 0, 1) };
    cur.vtype = vtype;
    // SAFETY: `sift_r3_mcxt_current` returns `CurrentMemoryContext`.
    cur.cx = unsafe { sift_r3_mcxt_current() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let hdr = unsafe { &*v.hdr };
    if col < 0 || col + 1 >= hdr.nchunks as c_int {
        return Err(invalid_err(format!(
            "sift: column {col} is not in the granule"
        )));
    }
    chunk_open_impl(v, col + 1, &mut cur.chunk)?;
    cur.open = true;
    Ok(())
}

pub(crate) fn vec_cursor_close_impl(cur: &mut CGranVecCursor) {
    // SAFETY: all non-null fields were allocated in `cur.cx` / scope.
    unsafe {
        if !cur.cc.is_null() {
            sift_cc_close(cur.cc);
        }
        if cur.dict_ready && !cur.dict.part {
            scope_free(cur.dict.off.cast_mut().cast());
            scope_free(cur.dict.bytes.cast_mut().cast());
        }
        scope_free(cur.dict_codes.cast());
        scope_free(cur.alp_all.cast());
        scope_free(cur.str_p.cast());
        scope_free(cur.str_len.cast());
        sift_str_own_free(&mut cur.str_own);
        scope_free(cur.exc.cast());
        scope_free(cur.exc_mask_own.cast());
        scope_free(cur.num);
        scope_free(cur.batch_p.cast());
        scope_free(cur.batch_len.cast());
        if cur.open {
            chunk_close_impl(&mut cur.chunk);
        }
        ptr::write_bytes(cur as *mut CGranVecCursor, 0, 1);
    }
}

fn cursor_exc(cur: &mut CGranVecCursor) -> Result<*const CVariantExcStream, SiftError> {
    let c = &cur.chunk;
    if !cur.exc.is_null() || c.exc.is_null() {
        return Ok(cur.exc.cast_const());
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let flags = unsafe { (*c.ref_).flags };
    if (flags & SIFT_CHUNK_HAS_OVERFLOW) == 0 {
        return Ok(cur.exc.cast_const());
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let h = unsafe { &*c.exc };
    let x = scope_alloc_t::<CVariantExcStream>(1, true)?;
    let mask = match chunk_exc_mask_impl(c) {
        Ok(m) => m,
        Err(e) => {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free(x.cast()) };
            return Err(e);
        }
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let entries = unsafe {
        c.exc
            .cast::<u8>()
            .add(core::mem::size_of::<CExcHeader>() + exc_mask_bytes(h.flags))
            .cast::<CVariantExcEntry>()
    };
    // SAFETY: `x` is valid.
    unsafe {
        (*x).n_entries = h.n_entries;
        (*x).payload_bytes = h.payload_bytes;
        (*x).exc_mask = mask;
        if (h.flags & SIFT_EXC_MASKED) == 0 {
            cur.exc_mask_own = mask.cast_mut();
        }
        (*x).entries = entries;
        (*x).payload_buf = entries.add(h.n_entries as usize + 1).cast::<u8>();
    }
    cur.exc = x;
    Ok(x.cast_const())
}

fn cursor_num(cur: &mut CGranVecCursor) -> Result<*mut c_void, SiftError> {
    if cur.num.is_null() {
        cur.num = scope_alloc((SIFT_VEC_LEN + SIFT_COL_PAD / 8 + 8) * 8, false)?;
    }
    Ok(cur.num)
}

fn cursor_ints(
    cur: &mut CGranVecCursor,
    k0: c_int,
    k1: c_int,
    out: *mut i64,
) -> Result<(), SiftError> {
    if !cur.prepared {
        cur.cc = chunk_cc_open_impl(&cur.chunk)?;
        cur.prepared = true;
    }
    if cur.cc.is_null() {
        return chunk_ints_impl(&cur.chunk, k0, k1, out);
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rs = unsafe { sift_cc_rs_handle(cur.cc) };
    let st = if k1 - k0 == cur.chunk.nnonnull {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_cc_decode(rs, out, &mut eb) }
    } else {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_cc_decode_range(rs, k0 as u32, (k1 - k0) as u32, out, &mut eb) }
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

fn cursor_dict_codes(cur: &mut CGranVecCursor, k0: c_int) -> Result<*const u32, SiftError> {
    if !cur.prepared {
        want_enc(&cur.chunk, cur.chunk.enc == SIFT_CENC_DICT_CODE)?;
        let mut codes = ptr::null();
        let mut codes_len = 0u32;
        chunk_dict_impl(&cur.chunk, &mut cur.dict, &mut codes, &mut codes_len)?;
        cur.dict_ready = true;
        if cur.chunk.nnonnull > 0 {
            let cap = cc_cap32(cur.chunk.nnonnull as u32);
            cur.dict_codes = scope_alloc_t::<u32>(cap, false)?;
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_rs_cc_blob_u32(
                        codes,
                        codes_len,
                        cur.chunk.nnonnull as u32,
                        cur.dict.n,
                        cur.dict_codes,
                        eb,
                    )
                }
            })?;
        }
        cur.prepared = true;
    }
    Ok(if !cur.dict_codes.is_null() {
        // SAFETY: `k0 <= cur.chunk.nnonnull`.
        unsafe { cur.dict_codes.add(k0 as usize) }
    } else {
        ptr::null()
    })
}

fn cursor_f8(cur: &mut CGranVecCursor, k0: c_int, k1: c_int) -> Result<*const f64, SiftError> {
    let vals = cursor_num(cur)?.cast::<f64>();
    want_enc(&cur.chunk, is_f8_enc(cur.chunk.enc))?;
    if cur.chunk.enc != SIFT_CENC_ALP {
        chunk_f8_impl(&cur.chunk, k0, k1, vals)?;
        return Ok(vals.cast_const());
    }
    if cur.alp_all.is_null() {
        let cap = cur.chunk.nnonnull as usize + SIFT_COL_PAD / 8 + 8;
        cur.alp_all = scope_alloc_t::<f64>(cap, false)?;
        chunk_f8_impl(&cur.chunk, 0, cur.chunk.nnonnull, cur.alp_all)?;
    }
    // SAFETY: `k0 <= cur.chunk.nnonnull`.
    Ok(unsafe { cur.alp_all.add(k0 as usize).cast_const() })
}

fn cursor_strs(
    cur: &mut CGranVecCursor,
    k0: c_int,
    k1: c_int,
) -> Result<(*const *const c_char, *const u32), SiftError> {
    let enc = cur.chunk.enc;
    let nn = cur.chunk.nnonnull;
    want_enc(&cur.chunk, is_str_enc(enc))?;
    if !cur.windowed
        && matches!(
            enc,
            SIFT_CENC_STR_BLOCK | SIFT_CENC_STR_FSST | SIFT_CENC_FIXED16 | SIFT_CENC_DICT_CODE
        )
    {
        if cur.str_p.is_null() {
            let cap = nn.max(1) as usize;
            cur.str_p = scope_alloc_t::<*const c_char>(cap, false)?;
            cur.str_len = scope_alloc_t::<u32>(cap, false)?;
            chunk_strs_own_impl(&cur.chunk, 0, nn, cur.str_p, cur.str_len, &mut cur.str_own)?;
        }
        // SAFETY: `k0 <= nn`.
        return Ok(
            (unsafe { cur.str_p.add(k0 as usize).cast_const() }, unsafe {
                cur.str_len.add(k0 as usize).cast_const()
            }),
        );
    }
    if cur.batch_p.is_null() {
        cur.batch_p = scope_alloc_t::<*const c_char>(SIFT_VEC_LEN, false)?;
        cur.batch_len = scope_alloc_t::<u32>(SIFT_VEC_LEN, false)?;
    }
    chunk_strs_own_impl(
        &cur.chunk,
        k0,
        k1,
        cur.batch_p,
        cur.batch_len,
        ptr::null_mut(),
    )?;
    Ok((cur.batch_p.cast_const(), cur.batch_len.cast_const()))
}

fn cursor_fill_ints(
    cur: &mut CGranVecCursor,
    k0: c_int,
    k1: c_int,
    nrows: usize,
    dst: &mut CSiftVec,
    valid: *const u64,
) -> Result<(), SiftError> {
    want_enc(&cur.chunk, is_int_enc(cur.chunk.enc))?;
    if cur.chunk.enc == SIFT_CENC_NUM64 {
        let mut sb = [0u8; 8];
        // SAFETY: `NUM64` chunk body starts with 8-byte scale.
        unsafe { ptr::copy_nonoverlapping(cur.chunk.body.cast::<u8>(), sb.as_mut_ptr(), 8) };
        dst.scale = i64::from_ne_bytes(sb) as i16;
    }
    let vals = cursor_num(cur)?.cast::<i64>();
    cursor_ints(cur, k0, k1, vals)?;
    if dst.all_valid {
        if dst.vtype == (SVEC_I64 as i32) || dst.vtype == (SVEC_NUM64 as i32) {
            if nrows > 0 {
                // SAFETY: `dst.data` has `nrows` `i64` slots.
                unsafe { ptr::copy_nonoverlapping(vals, dst.data.cast::<i64>(), nrows) };
            }
        } else if dst.vtype == (SVEC_I32 as i32) {
            let o = dst.data.cast::<i32>();
            for r in 0..nrows {
                // SAFETY: `r < nrows`.
                unsafe { *o.add(r) = *vals.add(r) as i32 };
            }
        } else {
            let o = dst.data.cast::<u8>();
            for r in 0..nrows {
                // SAFETY: `r < nrows`.
                unsafe { *o.add(r) = u8::from(*vals.add(r) != 0) };
            }
        }
        return Ok(());
    }
    if dst.vtype == (SVEC_BOOL as i32) {
        let o = dst.data.cast::<u8>();
        let mut k = 0usize;
        for r in 0..nrows {
            let v = if word_bit(valid, r) {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let x = u8::from(unsafe { *vals.add(k) } != 0);
                k += 1;
                x
            } else {
                0
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *o.add(r) = v };
        }
    } else if dst.vtype == (SVEC_I32 as i32) {
        let o = dst.data.cast::<i32>();
        let mut k = 0usize;
        for r in 0..nrows {
            let v = if word_bit(valid, r) {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let x = unsafe { *vals.add(k) } as i32;
                k += 1;
                x
            } else {
                0
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *o.add(r) = v };
        }
    } else {
        let o = dst.data.cast::<i64>();
        let mut k = 0usize;
        for r in 0..nrows {
            let v = if word_bit(valid, r) {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let x = unsafe { *vals.add(k) };
                k += 1;
                x
            } else {
                0
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *o.add(r) = v };
        }
    }
    Ok(())
}

fn cursor_fill_strs(
    cur: &mut CGranVecCursor,
    k0: c_int,
    k1: c_int,
    nrows: usize,
    dst: &mut CSiftVec,
    valid: *const u64,
) -> Result<(), SiftError> {
    let (p, len) = cursor_strs(cur, k0, k1)?;
    let mut k = 0usize;
    if dst.vtype == (SVEC_STRVIEW as i32) {
        let o = dst.data.cast::<SiftStrView>();
        for r in 0..nrows {
            if dst.all_valid || word_bit(valid, r) {
                // SAFETY: `k < k1 - k0`.
                let sv = vstr_make(unsafe { *p.add(k) }, unsafe { *len.add(k) });
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *o.add(r) = sv };
                k += 1;
            } else {
                // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
                unsafe { ptr::write_bytes(o.add(r), 0, 1) };
            }
        }
        return Ok(());
    }
    want_enc(
        &cur.chunk,
        matches!(dst.vtype as u32, SVEC_NUM128 | SVEC_UUID | SVEC_INTERVAL),
    )?;
    for r in 0..nrows {
        // SAFETY: `dst.data` has `nrows` 16-byte slots.
        let o = unsafe { dst.data.cast::<u8>().add(r * 16).cast::<u64>() };
        if !(dst.all_valid || word_bit(valid, r)) {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *o = 0;
                *o.add(1) = 0;
            }
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let sl = unsafe { *len.add(k) };
            if sl != 16 {
                return Err(corrupt_err(format!(
                    "sift: a 16-byte chunk holds a value of {sl} bytes"
                )));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let sp = unsafe { *p.add(k) };
            k += 1;
            if dst.vtype == (SVEC_UUID as i32) {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *o = load_be64(sp);
                    *o.add(1) = load_be64(sp.add(8));
                }
            } else {
                // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
                unsafe { ptr::copy_nonoverlapping(sp.cast::<u8>(), o.cast::<u8>(), 16) };
            }
        }
    }
    Ok(())
}

fn cursor_decode_inner(
    cur: &mut CGranVecCursor,
    row_off: u32,
    nrows: u16,
    dst: &mut CSiftVec,
    exc_out: *mut *const CVariantExcStream,
) -> Result<(), SiftError> {
    if (nrows as usize) > SIFT_VEC_LEN || (row_off + nrows as u32) > cur.chunk.nrows as u32 {
        return Err(invalid_err(format!(
            "sift: rows [{}, {}) of column {} are not in the granule",
            row_off,
            row_off + nrows as u32,
            cur.chunk.idx - 1
        )));
    }
    if (row_off as c_int) < cur.rank_word * 64 {
        cur.rank_word = 0;
        cur.rank_sum = 0;
    }
    let k0 = chunk_rank_advance_impl(
        &cur.chunk,
        &mut cur.rank_word,
        &mut cur.rank_sum,
        row_off as c_int,
    );
    let k1 = chunk_rank_advance_impl(
        &cur.chunk,
        &mut cur.rank_word,
        &mut cur.rank_sum,
        (row_off + nrows as u32) as c_int,
    );
    let mut local = [0u64; SIFT_VEC_WORDS];
    validity_slice(
        &cur.chunk,
        row_off as c_int,
        nrows as c_int,
        local.as_mut_ptr(),
    );
    dst.len = nrows;
    dst.dense = true;
    dst.sel = ptr::null_mut();
    dst.scale = 0;
    dst.dict = ptr::null();
    dst.all_valid = (k1 - k0) == nrows as c_int;
    let valid = if !dst.all_valid {
        // SAFETY: `dst.valid` has `SIFT_VEC_WORDS` slots.
        unsafe { ptr::copy_nonoverlapping(local.as_ptr(), dst.valid, SIFT_VEC_WORDS) };
        local.as_ptr()
    } else {
        ptr::null()
    };
    if !exc_out.is_null() {
        let ex = cursor_exc(cur)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *exc_out = ex };
    }
    unsafe fn scatter_vals<T: Copy + Default>(
        vals: *const T,
        out: *mut T,
        nrows: usize,
        all_valid: bool,
        valid: *const u64,
    ) {
        if all_valid {
            if nrows > 0 {
                // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
                unsafe { ptr::copy_nonoverlapping(vals, out, nrows) };
            }
        } else {
            let mut k = 0usize;
            for r in 0..nrows {
                let v = if word_bit(valid, r) {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let x = unsafe { *vals.add(k) };
                    k += 1;
                    x
                } else {
                    T::default()
                };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *out.add(r) = v };
            }
        }
    }
    match dst.vtype as u32 {
        SVEC_BOOL | SVEC_I32 | SVEC_I64 | SVEC_NUM64 => {
            cursor_fill_ints(cur, k0, k1, nrows as usize, dst, valid)?;
        }
        SVEC_F64 => {
            let vals = cursor_f8(cur, k0, k1)?;
            // SAFETY: `vals` and `dst.data` hold `nrows` f64 entries.
            unsafe {
                scatter_vals(
                    vals,
                    dst.data.cast::<f64>(),
                    nrows as usize,
                    dst.all_valid,
                    valid,
                )
            };
        }
        SVEC_DICT32 => {
            let code = cursor_dict_codes(cur, k0)?;
            // SAFETY: `code` and `dst.data` hold `nrows` u32 entries.
            unsafe {
                scatter_vals(
                    code,
                    dst.data.cast::<u32>(),
                    nrows as usize,
                    dst.all_valid,
                    valid,
                )
            };
            dst.dict = (&cur.dict as *const CGranuleDict).cast();
        }
        _ => {
            cursor_fill_strs(cur, k0, k1, nrows as usize, dst, valid)?;
        }
    }
    // SAFETY: `dst.data` has `SIFT_VEC_PAD` slack bytes after `nrows` cells.
    unsafe {
        ptr::write_bytes(
            dst.data
                .cast::<u8>()
                .add((nrows as usize) * vec_cell_size(dst.vtype)),
            0,
            SIFT_VEC_PAD,
        );
    }
    Ok(())
}

fn vec_cursor_decode_impl(
    cur: &mut CGranVecCursor,
    row_off: u32,
    nrows: u16,
    dst: &mut CSiftVec,
    exc_out: *mut *const CVariantExcStream,
) -> Result<(), SiftError> {
    // SAFETY: switch to `cur.cx` and restore even on error.
    let old = unsafe { sift_r3_mcxt_switch(cur.cx) };
    let r = cursor_decode_inner(cur, row_off, nrows, dst, exc_out);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let _ = sift_r3_mcxt_switch(old);
    }
    r
}

fn granule_decode_vec_impl(
    v: &CGranuleView,
    col: c_int,
    row_off: u16,
    nrows: u16,
    dst: &mut CSiftVec,
    exc_out: *mut *const CVariantExcStream,
) -> Result<(), SiftError> {
    // SAFETY: zeroed cursor initialized by `vec_cursor_open_impl`.
    let mut cur: CGranVecCursor = unsafe { core::mem::zeroed() };
    let views = matches!(
        dst.vtype as u32,
        SVEC_STRVIEW | SVEC_UUID | SVEC_NUM128 | SVEC_INTERVAL
    );
    vec_cursor_open_impl(v, col, dst.vtype, &mut cur)?;
    cur.windowed = true;
    let r = vec_cursor_decode_impl(&mut cur, row_off as u32, nrows, dst, exc_out);
    if let Err(e) = r {
        vec_cursor_close_impl(&mut cur);
        return Err(e);
    }
    if cur.dict_ready {
        let d = match scope_alloc_t::<CGranuleDict>(1, false) {
            Ok(p) => p,
            Err(e) => {
                vec_cursor_close_impl(&mut cur);
                return Err(e);
            }
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *d = cur.dict };
        dst.dict = d.cast();
        cur.dict_ready = false;
    }
    if !cur.cc.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_cc_close(cur.cc) };
        cur.cc = ptr::null_mut();
    }
    if cur.exc.is_null() {
        if views {
            chunk_release_strs_impl(&mut cur.chunk);
        } else {
            chunk_close_impl(&mut cur.chunk);
        }
    } else if (cur.chunk.owned & SIFT_CHUNK_OWN_VALID) != 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(cur.chunk.validity.cast_mut().cast()) };
        cur.chunk.owned &= !SIFT_CHUNK_OWN_VALID;
    }
    cur.open = false;
    cur.exc = ptr::null_mut();
    cur.exc_mask_own = ptr::null_mut();
    if views {
        cur.str_own = CStrOwn::default();
    }
    vec_cursor_close_impl(&mut cur);
    Ok(())
}
