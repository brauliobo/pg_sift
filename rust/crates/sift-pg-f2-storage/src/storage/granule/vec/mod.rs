use sift_pg_base::zero::FromZeros;
pub mod layout;
use crate::f2::storage::abi::granule::{
    CChunk, CExcHeader, CGranuleDict, CGranuleView, COLUMN_PADDING_BYTES, SIFT_EXC_MASKED,
};
use crate::f2::storage::abi::granule_gp::{
    CArrayLayout, CGranVecCursor, CKeyPresentHdr, CSiftVec, CStrOwn, CVariantExcEntry,
    CVariantExcStream, FLOAT_BYTE_STREAM_SPLIT, SIFT_CENC_ALL_NULL, SIFT_CENC_ALP,
    SIFT_CENC_ALP_RD, SIFT_CENC_BOOL_BITS, SIFT_CENC_DICT_CODE, SIFT_CENC_FIXED16,
    SIFT_CENC_FLOAT_RAW, SIFT_CENC_INT_CONST, SIFT_CENC_INT_DELTA, SIFT_CENC_INT_FOR,
    SIFT_CENC_INTERVAL16, SIFT_CENC_KEY_PRESENT, SIFT_CENC_LIST_LEN, SIFT_CENC_NUM64,
    SIFT_CENC_NUM128, SIFT_CENC_RLE, SIFT_CENC_STR_BLOCK, SIFT_CENC_STR_FSST, SIFT_CENC_STR_INLINE,
    SIFT_CENC_STR_PROMO, SIFT_CENC_STR_VIEW, SIFT_CENC_UUID16, SIFT_CHUNK_ALL_NULL,
    SIFT_CHUNK_ELEMS, SIFT_CHUNK_HAS_OVERFLOW, SIFT_CHUNK_OWN_VALID, SIFT_ENC_KEY_ALL_ABSENT,
    SIFT_ENC_KEY_ALL_PRESENT, SIFT_ENC_KEY_ANY, SIFT_ENC_KEY_EQ_VALID, SIFT_KP_ARRAY16,
    SIFT_KP_BITMAP, SIFT_KP_NEG_ARRAY16, SIFT_MASK_ALL_ONE, SIFT_MASK_ALL_ZERO, SIFT_MASK_BITS,
    SIFT_VEC_ALIGN, SIFT_VEC_LEN, SIFT_VEC_PAD, SIFT_VEC_WORDS, SVEC_BOOL, SVEC_DICT32, SVEC_F64,
    SVEC_I32, SVEC_I64, SVEC_INTERVAL, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW, SVEC_UUID, cc_cap32,
    chunk_keyp, chunk_zeroed, exc_mask_bytes, sift_cc_close, sift_cc_rs_handle,
    sift_r3_mcxt_current, vec_cell_size, vstr_make,
};
use crate::f2::storage::codec::core::{sift_rs_cc_decode, sift_rs_cc_decode_range};
use crate::f2::storage::common::{
    corrupt_err, invalid_err, scope_alloc, scope_alloc_t, scope_free, unsupported_err,
};
use crate::f2::storage::granule::codes::sift_rs_cc_blob_u32;
use crate::f2::storage::granule::dec::{
    chunk_cc_open_impl, chunk_close_impl, chunk_dict_impl, chunk_exc_mask_impl, chunk_f8_impl,
    chunk_ints_impl, chunk_open_impl, chunk_rank_advance_impl, chunk_release_strs_impl,
    chunk_strs_own_impl, sift_str_own_free,
};
use core::ffi::{c_char, c_int};
use core::ptr;
pub use layout::*;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::sys::simd::agg_kern::SiftStrView;
#[inline]
fn load_word(bits: *const u8, nbytes: u32, at: u32) -> u64 {
    let mut w = 0u64;
    if at < nbytes {
        let take = (nbytes - at).min(8) as usize;
        unsafe {
            sift_pg_base::guard::copy_opt(bits.add(at as usize), (&raw mut w).cast::<u8>(), take);
        }
    }
    w
}
fn bits_slice(bits: *const u8, nbytes: u32, from: c_int, n: c_int, words: *mut u64) {
    unsafe {
        let ws = sift_pg_base::guard::opt_slice_mut(words, SIFT_VEC_WORDS);
        ws.fill(0);
        for (w, slot) in ws.iter_mut().take((n as usize).div_ceil(64)).enumerate() {
            let bit = (from as u32) + 64 * (w as u32);
            let sh = bit & 7;
            let lo = load_word(bits, nbytes, bit >> 3);
            *slot = if sh == 0 {
                lo
            } else {
                (lo >> sh) | (load_word(bits, nbytes, (bit >> 3) + 8) << (64 - sh))
            };
        }
        if (n & 63) != 0 {
            ws[(n >> 6) as usize] &= (1u64 << (n & 63)) - 1;
        }
    }
}
fn validity_slice(c: &CChunk, from: c_int, n: c_int, words: *mut u64) {
    unsafe {
        let flags = (&*c.ref_).flags;
        let ws = sift_pg_base::guard::opt_slice_mut(words, SIFT_VEC_WORDS);
        if (flags & SIFT_CHUNK_ALL_NULL) != 0 {
            ws.fill(0);
        } else if c.validity.is_null() {
            let full = (n >> 6) as usize;
            ws[..full].fill(u64::MAX);
            ws[full..].fill(0);
            if (n & 63) != 0 {
                ws[full] = (1u64 << (n & 63)) - 1;
            }
        } else {
            bits_slice(c.validity, ((c.nrows + 7) >> 3) as u32, from, n, words);
        }
    }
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
            | FLOAT_BYTE_STREAM_SPLIT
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
    unsafe { sift_pg_base::guard::copy_opt(p.cast::<u8>(), b.as_mut_ptr(), 8) };
    u64::from_be_bytes(b)
}
fn vec_cursor_open_impl(
    v: &CGranuleView,
    col: c_int,
    vtype: c_int,
    cur: &mut CGranVecCursor,
) -> Result<(), SiftError> {
    unsafe {
        *(cur as *mut CGranVecCursor) = sift_pg_base::zero::FromZeros::new_zeroed();
        cur.vtype = vtype;
        cur.cx = sift_r3_mcxt_current().cast();
        let hdr = &*v.hdr;
        if col < 0 || col + 1 >= i32::from(hdr.nchunks) {
            return Err(invalid_err(format!(
                "sift: column {col} is not in the granule"
            )));
        }
        chunk_open_impl(v, col + 1, &mut cur.chunk)?;
        cur.open = true;
        Ok(())
    }
}
pub(crate) fn vec_cursor_close_impl(cur: &mut CGranVecCursor) {
    unsafe {
        if !cur.cc.is_null() {
            sift_cc_close(cur.cc.cast());
        }
        if cur.dict_ready && !cur.dict.part {
            scope_free(cur.dict.off.cast_mut());
            scope_free(cur.dict.bytes.cast_mut());
        }
        scope_free(cur.dict_codes);
        scope_free(cur.alp_all);
        scope_free(cur.str_p);
        scope_free(cur.str_len);
        sift_str_own_free(&mut cur.str_own);
        scope_free(cur.exc);
        scope_free(cur.exc_mask_own);
        scope_free(cur.num);
        scope_free(cur.batch_p);
        scope_free(cur.batch_len);
        if cur.open {
            chunk_close_impl(&mut cur.chunk);
        }
        *(cur as *mut CGranVecCursor) = sift_pg_base::zero::FromZeros::new_zeroed();
    }
}
fn cursor_exc(cur: &mut CGranVecCursor) -> Result<*const CVariantExcStream, SiftError> {
    unsafe {
        let c = &cur.chunk;
        if !cur.exc.is_null() || c.exc.is_null() {
            return Ok(cur.exc.cast_const());
        }
        let flags = (&*c.ref_).flags;
        if (flags & SIFT_CHUNK_HAS_OVERFLOW) == 0 {
            return Ok(cur.exc.cast_const());
        }
        let h = &*c.exc;
        let x = scope_alloc_t::<CVariantExcStream>(1, true)?;
        let mask = match chunk_exc_mask_impl(c) {
            Ok(m) => m,
            Err(e) => {
                scope_free(x);
                return Err(e);
            }
        };
        let entries = c
            .exc
            .byte_add(core::mem::size_of::<CExcHeader>() + exc_mask_bytes(h.flags))
            .cast::<CVariantExcEntry>();
        let stream = &mut *x;
        stream.n_entries = h.n_entries;
        stream.payload_bytes = h.payload_bytes;
        stream.exc_mask = mask;
        if (h.flags & SIFT_EXC_MASKED) == 0 {
            cur.exc_mask_own = mask.cast_mut();
        }
        stream.entries = entries;
        stream.payload_buf = entries.add(h.n_entries as usize + 1).cast::<u8>();
        cur.exc = x;
        Ok(x.cast_const())
    }
}
fn cursor_num(cur: &mut CGranVecCursor) -> Result<*mut u8, SiftError> {
    if cur.num.is_null() {
        cur.num = scope_alloc((SIFT_VEC_LEN + COLUMN_PADDING_BYTES / 8 + 8) * 8, false)?;
    }
    Ok(cur.num.cast())
}
fn cursor_ints(cur: &mut CGranVecCursor, k0: c_int, k1: c_int) -> Result<&[i64], SiftError> {
    unsafe {
        let out = cursor_num(cur)?.cast::<i64>();
        if !cur.prepared {
            cur.cc = chunk_cc_open_impl(&cur.chunk)?.cast();
            cur.prepared = true;
        }
        let n = k1 - k0;
        if cur.cc.is_null() {
            chunk_ints_impl(&cur.chunk, k0, k1, out)?;
        } else {
            let rs = sift_cc_rs_handle(cur.cc);
            if n == cur.chunk.nnonnull {
                sift_rs_cc_decode(rs, out)?;
            } else {
                sift_rs_cc_decode_range(rs, k0 as u32, n as u32, out)?;
            }
        }
        Ok(opt_slice(out, n as usize))
    }
}
fn cursor_dict_codes(cur: &mut CGranVecCursor, k0: c_int) -> Result<*const u32, SiftError> {
    unsafe {
        if !cur.prepared {
            want_enc(&cur.chunk, cur.chunk.enc == SIFT_CENC_DICT_CODE)?;
            let (mut codes, mut codes_len) = (ptr::null(), 0u32);
            chunk_dict_impl(&cur.chunk, &mut cur.dict, &mut codes, &mut codes_len)?;
            cur.dict_ready = true;
            if cur.chunk.nnonnull > 0 {
                let cap = cc_cap32(cur.chunk.nnonnull as u32);
                cur.dict_codes = scope_alloc_t::<u32>(cap, false)?;
                (sift_rs_cc_blob_u32(
                    codes,
                    codes_len,
                    cur.chunk.nnonnull as u32,
                    cur.dict.n,
                    cur.dict_codes,
                ))?;
            }
            cur.prepared = true;
        }
        Ok(if !cur.dict_codes.is_null() {
            cur.dict_codes.add(k0 as usize)
        } else {
            ptr::null()
        })
    }
}
fn cursor_f8(cur: &mut CGranVecCursor, k0: c_int, k1: c_int) -> Result<*const f64, SiftError> {
    let vals = cursor_num(cur)?.cast::<f64>();
    want_enc(&cur.chunk, is_f8_enc(cur.chunk.enc))?;
    if cur.chunk.enc != SIFT_CENC_ALP {
        chunk_f8_impl(&cur.chunk, k0, k1, vals)?;
        return Ok(vals.cast_const());
    }
    if cur.alp_all.is_null() {
        let cap = cur.chunk.nnonnull as usize + COLUMN_PADDING_BYTES / 8 + 8;
        cur.alp_all = scope_alloc_t::<f64>(cap, false)?;
        chunk_f8_impl(&cur.chunk, 0, cur.chunk.nnonnull, cur.alp_all)?;
    }
    Ok(unsafe { cur.alp_all.add(k0 as usize).cast_const() })
}
fn cursor_strs(
    cur: &mut CGranVecCursor,
    k0: c_int,
    k1: c_int,
) -> Result<(*const *const c_char, *const u32), SiftError> {
    unsafe {
        let (enc, nn) = (cur.chunk.enc, cur.chunk.nnonnull);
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
            return Ok((
                cur.str_p.add(k0 as usize).cast_const(),
                cur.str_len.add(k0 as usize).cast_const(),
            ));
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
}
use core::mem::MaybeUninit;
unsafe fn vector_slots<T>(dst: &mut CSiftVec, n: usize) -> &mut [MaybeUninit<T>] {
    let data = dst.data.cast::<MaybeUninit<T>>();
    unsafe { opt_slice_mut(data, n) }
}
fn scatter_values<T: Default>(
    output: &mut [MaybeUninit<T>],
    valid: &[u64],
    mut value: impl FnMut(usize) -> T,
) {
    let mut k = 0;
    for (r, slot) in output.iter_mut().enumerate() {
        slot.write(
            if valid.is_empty() || valid[r >> 6] & (1 << (r & 63)) != 0 {
                let v = value(k);
                k += 1;
                v
            } else {
                T::default()
            },
        );
    }
}
fn cursor_fill_ints(
    cur: &mut CGranVecCursor,
    k0: c_int,
    k1: c_int,
    nrows: usize,
    dst: &mut CSiftVec,
    valid: &[u64],
) -> Result<(), SiftError> {
    unsafe {
        want_enc(&cur.chunk, is_int_enc(cur.chunk.enc))?;
        if cur.chunk.enc == SIFT_CENC_NUM64 {
            let mut sb = [0u8; 8];
            sift_pg_base::guard::copy_opt(cur.chunk.body.cast::<u8>(), sb.as_mut_ptr(), 8);
            dst.scale = i64::from_ne_bytes(sb) as i16;
        }
        let vals = cursor_ints(cur, k0, k1)?;
        match dst.vtype as u32 {
            SVEC_BOOL => scatter_values(vector_slots::<u8>(dst, nrows), valid, |k| {
                u8::from(vals[k] != 0)
            }),
            SVEC_I32 => scatter_values(vector_slots::<i32>(dst, nrows), valid, |k| vals[k] as i32),
            _ => scatter_values(vector_slots::<i64>(dst, nrows), valid, |k| vals[k]),
        }
        Ok(())
    }
}
fn cursor_fill_strs(
    cur: &mut CGranVecCursor,
    k0: c_int,
    k1: c_int,
    nrows: usize,
    dst: &mut CSiftVec,
    valid: &[u64],
) -> Result<(), SiftError> {
    unsafe {
        let (p, len) = cursor_strs(cur, k0, k1)?;
        let n = (k1 - k0) as usize;
        let pointers = opt_slice(p, n);
        let lengths = opt_slice(len, n);
        if dst.vtype == (SVEC_STRVIEW as i32) {
            let views = vector_slots::<SiftStrView>(dst, nrows);
            scatter_values(views, valid, |k| vstr_make(pointers[k], lengths[k]));
            return Ok(());
        }
        let mut k = 0;
        want_enc(
            &cur.chunk,
            matches!(dst.vtype as u32, SVEC_NUM128 | SVEC_UUID | SVEC_INTERVAL),
        )?;
        let all_valid = dst.all_valid;
        let uuid = dst.vtype == SVEC_UUID as i32;
        let pairs = vector_slots::<[u64; 2]>(dst, nrows);
        for (r, pair) in pairs.iter_mut().enumerate() {
            if !all_valid && valid[r >> 6] & (1 << (r & 63)) == 0 {
                pair.write([0; 2]);
            } else {
                let sl = lengths[k];
                if sl != 16 {
                    return Err(corrupt_err(format!(
                        "sift: a 16-byte chunk holds a value of {sl} bytes"
                    )));
                }
                let sp = pointers[k];
                k += 1;
                if uuid {
                    pair.write([load_be64(sp), load_be64(sp.add(8))]);
                } else {
                    sift_pg_base::guard::copy_opt(
                        sp.cast::<u8>(),
                        pair.as_mut_ptr().cast::<u8>(),
                        16,
                    );
                }
            }
        }
        Ok(())
    }
}
fn cursor_decode_inner(
    cur: &mut CGranVecCursor,
    row_off: u32,
    nrows: u16,
    dst: &mut CSiftVec,
    exc_out: *mut *const CVariantExcStream,
) -> Result<(), SiftError> {
    unsafe {
        if (nrows as usize) > SIFT_VEC_LEN || (row_off + nrows as u32) > cur.chunk.nrows as u32 {
            return Err(invalid_err(format!(
                "sift: rows [{}, {}) of column {} are not in the granule",
                row_off,
                row_off + nrows as u32,
                cur.chunk.idx - 1
            )));
        }
        if (row_off as i32) < cur.rank_word * 64 {
            cur.rank_word = 0;
            cur.rank_sum = 0;
        }
        let k0 = chunk_rank_advance_impl(
            &cur.chunk,
            &mut cur.rank_word,
            &mut cur.rank_sum,
            row_off as i32,
        );
        let k1 = chunk_rank_advance_impl(
            &cur.chunk,
            &mut cur.rank_word,
            &mut cur.rank_sum,
            (row_off + nrows as u32) as i32,
        );
        let mut local = [0u64; SIFT_VEC_WORDS];
        validity_slice(
            &cur.chunk,
            row_off as i32,
            i32::from(nrows),
            local.as_mut_ptr(),
        );
        dst.len = nrows;
        dst.dense = true;
        dst.sel = ptr::null_mut();
        dst.scale = 0;
        dst.dict = ptr::null();
        dst.all_valid = (k1 - k0) == i32::from(nrows);
        let valid = if !dst.all_valid {
            sift_pg_base::guard::copy_opt(local.as_ptr(), dst.valid, SIFT_VEC_WORDS);
            local.as_slice()
        } else {
            &[]
        };
        if !exc_out.is_null() {
            let ex = cursor_exc(cur)?;
            *exc_out = ex;
        }
        let count = (k1 - k0) as usize;
        match dst.vtype as u32 {
            SVEC_BOOL | SVEC_I32 | SVEC_I64 | SVEC_NUM64 => {
                cursor_fill_ints(cur, k0, k1, nrows as usize, dst, valid)?;
            }
            SVEC_F64 => {
                let vals = cursor_f8(cur, k0, k1)?;
                let values = opt_slice(vals, count);
                scatter_values(vector_slots::<f64>(dst, nrows as usize), valid, |k| {
                    values[k]
                });
            }
            SVEC_DICT32 => {
                let code = cursor_dict_codes(cur, k0)?;
                let values = opt_slice(code, count);
                scatter_values(vector_slots::<u32>(dst, nrows as usize), valid, |k| {
                    values[k]
                });
                dst.dict = (&raw const cur.dict).cast();
            }
            _ => {
                cursor_fill_strs(cur, k0, k1, nrows as usize, dst, valid)?;
            }
        }
        sift_pg_base::guard::opt_slice_mut(
            dst.data
                .cast::<u8>()
                .add((nrows as usize) * vec_cell_size(dst.vtype)),
            SIFT_VEC_PAD,
        )
        .fill(0);
        Ok(())
    }
}
fn vec_cursor_decode_impl(
    cur: &mut CGranVecCursor,
    row_off: u32,
    nrows: u16,
    dst: &mut CSiftVec,
    exc_out: *mut *const CVariantExcStream,
) -> Result<(), SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cur.cx.cast());
        let r = cursor_decode_inner(cur, row_off, nrows, dst, exc_out);
        {
            drop(_mcxt);
        }
        r
    }
}
fn granule_decode_vec_impl(
    v: &CGranuleView,
    col: c_int,
    row_off: u16,
    nrows: u16,
    dst: &mut CSiftVec,
    exc_out: *mut *const CVariantExcStream,
) -> Result<(), SiftError> {
    unsafe {
        let mut cur: CGranVecCursor = FromZeros::new_zeroed();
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
            *d = cur.dict;
            dst.dict = d.cast();
            cur.dict_ready = false;
        }
        if !cur.cc.is_null() {
            sift_cc_close(cur.cc.cast());
            cur.cc = ptr::null_mut();
        }
        if cur.exc.is_null() {
            if views {
                chunk_release_strs_impl(&mut cur.chunk);
            } else {
                chunk_close_impl(&mut cur.chunk);
            }
        } else if (cur.chunk.owned & SIFT_CHUNK_OWN_VALID) != 0 {
            scope_free(cur.chunk.validity.cast_mut());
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
}
