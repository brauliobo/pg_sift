//! Live C-ABI cutover replacing `src/col/granule/dec.c` and `src/col/granule/dec_a.c`.

pub mod chunks;
pub mod decode;
pub mod exports;
#[allow(unused_imports)]
pub use chunks::*;
#[allow(unused_imports)]
pub use decode::*;
#[allow(unused_imports)]
pub use exports::*;

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::granule_abi::{
    CChunk, CChunkRef, CExcHeader, CGranuleDict, CGranulePartDict, CGranuleView, CStrCell,
    SIFT_COL_PAD, SIFT_DICT_KIND_STR, SIFT_DICT_KIND_ZSTD, SIFT_EXC_KINDS_PACKED, SIFT_EXC_MASKED,
    sift_f2d_gran_bss_decode_f8,
};
use crate::f2d_storage_ffi::granule_codes_ffi::{
    sift_rs_cc_blob_u32, sift_rs_granule_point_str, sift_rs_granule_point_str_codes,
    sift_rs_granule_point_strs, sift_rs_granule_point_tag, sift_rs_granule_str_codes_cap,
};
use crate::f2d_storage_ffi::granule_core_ffi::{
    sift_rs_granule_chunk_len, sift_rs_granule_strs_range, sift_rs_granule_tags,
};
use crate::f2d_storage_ffi::granule_core_ffi::{
    sift_rs_granule_f8, sift_rs_granule_ints, sift_rs_granule_point_f8, sift_rs_granule_point_ints,
};
use crate::f2d_storage_ffi::granule_frame_ffi::{
    sift_rs_frames_block_strs, sift_rs_frames_f8, sift_rs_frames_f8_sel, sift_rs_frames_ints,
    sift_rs_frames_ints_sel, sift_rs_frames_strs,
};
use crate::f2d_storage_ffi::granule_fsst_ffi::sift_rs_fsst_chunk_range;
use crate::f2d_storage_ffi::granule_promo_ffi::sift_rs_promo_strs;
use crate::flip3_f2_storage::codec_ffi::{
    sift_rs_cc_decode, sift_rs_cc_decode_range, sift_rs_cc_decode_sel, sift_rs_cc_drop,
    sift_rs_cc_open,
};
use crate::flip3_f2_storage::granule_float_ffi::{
    sift_rs_alp_f8, sift_rs_alp_f8_sel, sift_rs_alp_rd_f8, sift_rs_alp_rd_open,
};
use crate::r3_f2_gp_ffi::granule_abi::{
    CAlpRd, CArena, CArenaErr, CArenaScope, CKeyPresentHdr, CStrOwn, CVariantExcEntry,
    SIFT_CENC_ALL_NULL, SIFT_CENC_ALP, SIFT_CENC_ALP_RD, SIFT_CENC_BOOL_BITS, SIFT_CENC_DICT_CODE,
    SIFT_CENC_FIXED16, SIFT_CENC_FLOAT_BSS, SIFT_CENC_FLOAT_RAW, SIFT_CENC_INT_CONST,
    SIFT_CENC_INT_DELTA, SIFT_CENC_INT_FOR, SIFT_CENC_INTERVAL16, SIFT_CENC_KEY_PRESENT,
    SIFT_CENC_LIST_LEN, SIFT_CENC_NUM64, SIFT_CENC_NUM128, SIFT_CENC_RLE, SIFT_CENC_STR_BLOCK,
    SIFT_CENC_STR_FSST, SIFT_CENC_STR_INLINE, SIFT_CENC_STR_PROMO, SIFT_CENC_STR_VIEW,
    SIFT_CENC_UUID16, SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_ALL_VALID, SIFT_CHUNK_COMPRESSED,
    SIFT_CHUNK_ELEMS, SIFT_CHUNK_GROUP_SHIFT, SIFT_CHUNK_HAS_KINDS, SIFT_CHUNK_HAS_OVERFLOW,
    SIFT_CHUNK_OWN_EXC, SIFT_CHUNK_OWN_RAW, SIFT_CHUNK_OWN_VALID, SIFT_CHUNK_RAW_MAX,
    SIFT_DICT_GRANULE_MAX, SIFT_ENC_FRAMED, SIFT_ENC_KEY_HAS_MASK, SIFT_ENC_MASK,
    SIFT_ENC_NONNULL_SPARSE, SIFT_ENC_NULL_SPARSE, SIFT_ENC_PART_DICT, SIFT_EXC_MASK_WORDS,
    SIFT_EXC_SPARSE_MAX, SIFT_GRANULE_ROWS, SIFT_KP_ARRAY16, SIFT_KP_BITMAP, SIFT_KP_NEG_ARRAY16,
    SIFT_SEL_SLACK, SIFT_VEC_LEN, SIFT_VEC_WORDS, cc_cap32, chunk_exc_len, chunk_raw,
    chunk_set_exc_len, chunk_set_keyp, chunk_set_raw, chunk_zeroed, exc_block_len, exc_kind,
    exc_mask_bytes, granule_dict_zeroed, part_dict_zstd, sift_cc_close, sift_cc_rs_handle,
    sift_colz_decompress, sift_r3_arena_enter, sift_r3_arena_fill_err, sift_r3_arena_leave,
    sift_r3_cc_decode_strs_dict_try, sift_r3_cc_open_rows_try, sift_r3_granule_part_dict_try,
    sift_r3_mask_to_sel16, view_hdr_chunks,
};
use crate::r3_f2_gp_ffi::granule_vec_ffi::key_present_check_impl;
use crate::r3_f2_gp_ffi::{
    corrupt_err, err_from_buf, invalid_err, maxalign, maxalign_u64, range_within, scope_alloc,
    scope_alloc_t, scope_free, unsupported_err,
};
use crate::simd_ffi::agg_kern::SiftStrView;

#[inline]
pub(crate) fn chunk_framed(c: &CChunk) -> bool {
    // SAFETY: `c.ref_` points to the granule header's chunk ref.
    let rf = unsafe { &*c.ref_ };
    (rf.enc & SIFT_ENC_FRAMED) != 0
}

#[inline]
pub(crate) fn chunk_row_valid(c: &CChunk, row: usize) -> bool {
    // SAFETY: `c.ref_` is valid for an opened chunk.
    let rf = unsafe { &*c.ref_ };
    if (rf.flags & SIFT_CHUNK_ALL_NULL) != 0 {
        return false;
    }
    if c.validity.is_null() {
        return true;
    }
    // SAFETY: `c.validity` covers `c.nrows` bits and `row < c.nrows`.
    let b = unsafe { *c.validity.add(row >> 3) };
    ((b >> (row & 7)) & 1) != 0
}

#[inline]
unsafe fn chunk_ptr_checked(v: &CGranuleView, idx: c_int) -> Result<*const c_char, SiftError> {
    // SAFETY: `v.hdr` is valid and `idx < hdr.nchunks`.
    let rf = unsafe { &*view_hdr_chunks(v).add(idx as usize) };
    if !v.chunks.is_null() {
        if rf.len == 0 {
            return Ok(v.rec);
        }
        // SAFETY: `v.chunks` has `hdr.nchunks` entries.
        let p = unsafe { *v.chunks.add(idx as usize) };
        if p.is_null() {
            return Err(invalid_err(format!(
                "sift: chunk {idx} is not loaded in the granule view"
            )));
        }
        return Ok(p);
    }
    // SAFETY: `rf.off` was validated when `v` was opened.
    Ok(unsafe { v.rec.add(rf.off as usize) })
}

#[inline]
fn body_holds(c: &CChunk, n: u64) -> Result<(), SiftError> {
    if n > c.body_len as u64 {
        return Err(corrupt_err(format!(
            "sift: the {} values of a chunk of encoding {} need {} bytes of its {}",
            c.nnonnull, c.enc, n, c.body_len
        )));
    }
    Ok(())
}

#[inline]
fn inline_table(c: &CChunk) -> u64 {
    4 * (c.nnonnull as u64 + 1)
}

#[inline]
fn view_table(c: &CChunk) -> u64 {
    (c.nnonnull as u64) * (core::mem::size_of::<SiftStrView>() as u64)
}

fn inline_str(c: &CChunk, k: u32) -> Result<(*const c_char, u32), SiftError> {
    let table = inline_table(c);
    // SAFETY: caller verified `body_holds(c, table)` and `k < c.nnonnull`.
    let base = unsafe { c.body.cast::<u8>().add(4 * k as usize) };
    let mut b0 = [0u8; 4];
    let mut b1 = [0u8; 4];
    // SAFETY: `k + 1 <= c.nnonnull` so 8 bytes are within `table <= c.body_len`.
    unsafe {
        ptr::copy_nonoverlapping(base, b0.as_mut_ptr(), 4);
        ptr::copy_nonoverlapping(base.add(4), b1.as_mut_ptr(), 4);
    }
    let o0 = u32::from_ne_bytes(b0);
    let o1 = u32::from_ne_bytes(b1);
    if o1 < o0 || (o1 as u64) > (c.body_len as u64 - table) {
        return Err(corrupt_err(
            "sift: an inline string of a chunk is past its end",
        ));
    }
    // SAFETY: `table + o0 <= c.body_len`.
    let p = unsafe { c.body.add(table as usize + o0 as usize) };
    Ok((p, o1 - o0))
}

fn view_str(c: &CChunk, k: u32) -> Result<(*const c_char, u32), SiftError> {
    let table = view_table(c);
    // SAFETY: caller verified `body_holds(c, table)` and `k < c.nnonnull`.
    let at = unsafe {
        c.body
            .add((k as usize) * core::mem::size_of::<SiftStrView>())
    };
    let mut raw = [0u8; 16];
    // SAFETY: `SiftStrView` is 16 bytes inside `table <= c.body_len`.
    unsafe { ptr::copy_nonoverlapping(at.cast::<u8>(), raw.as_mut_ptr(), 16) };
    let vlen = u32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let voff = u64::from_ne_bytes([
        raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15],
    ]);
    if vlen > 12 && !range_within(voff, vlen as u64, c.body_len as u64 - table) {
        return Err(corrupt_err(format!(
            "sift: a string of a chunk lies outside its {} bytes",
            c.body_len
        )));
    }
    let p = if vlen <= 12 {
        // SAFETY: `prefix` starts at byte offset 4 inside `SiftStrView`.
        unsafe { at.add(4) }
    } else {
        // SAFETY: `table + voff <= c.body_len`.
        unsafe { c.body.add(table as usize + voff as usize) }
    };
    Ok((p, vlen))
}

pub(crate) fn chunk_open_str_inline_impl(
    c: &CChunk,
) -> Result<(*const u32, *const c_char), SiftError> {
    let table = inline_table(c);
    body_holds(c, table)?;
    let mut b0 = [0u8; 4];
    // SAFETY: `table >= 4`, verified by `body_holds`.
    unsafe { ptr::copy_nonoverlapping(c.body.cast::<u8>(), b0.as_mut_ptr(), 4) };
    let first = u32::from_ne_bytes(b0);
    if first != 0 {
        return Err(corrupt_err(format!(
            "sift: the strings of an inline chunk start at {first}"
        )));
    }
    for k in 0..c.nnonnull as u32 {
        let _ = inline_str(c, k)?;
    }
    // SAFETY: `c.body` is aligned or read via `u32` offsets table of length `table`.
    Ok((c.body.cast::<u32>(), unsafe { c.body.add(table as usize) }))
}

pub(crate) fn chunk_open_str_view_impl(
    c: &CChunk,
) -> Result<(*const c_char, *const c_char), SiftError> {
    let table = view_table(c);
    body_holds(c, table)?;
    for k in 0..c.nnonnull as u32 {
        let _ = view_str(c, k)?;
    }
    // SAFETY: `table <= c.body_len`.
    Ok((c.body, unsafe { c.body.add(table as usize) }))
}

fn check_validity_ref(rf: &CChunkRef, nrows: c_int) -> Result<(), SiftError> {
    if rf.nnonnull > nrows as u32
        || ((rf.enc & SIFT_ENC_NULL_SPARSE) != 0 && (rf.enc & SIFT_ENC_NONNULL_SPARSE) != 0)
    {
        return Err(corrupt_err(format!(
            "sift: a chunk of {nrows} rows says {} have a value, or lists both its nulls and its values",
            rf.nnonnull
        )));
    }
    Ok(())
}

fn check_row_list(rf: &CChunkRef, p: *const u8, nrows: c_int) -> Result<(), SiftError> {
    let nulls = (rf.enc & SIFT_ENC_NULL_SPARSE) != 0;
    check_validity_ref(rf, nrows)?;
    let mut lb = [0u8; 2];
    // SAFETY: caller verified `len >= 2`.
    unsafe { ptr::copy_nonoverlapping(p, lb.as_mut_ptr(), 2) };
    let listed = u16::from_ne_bytes(lb) as u32;
    let expect = if nulls {
        nrows as u32 - rf.nnonnull
    } else {
        rf.nnonnull
    };
    if listed != expect {
        return Err(corrupt_err(format!(
            "sift: a list of {listed} rows does not match the {} rows with a value",
            rf.nnonnull
        )));
    }
    let mut prev: i32 = -1;
    for i in 0..listed as usize {
        let mut rb = [0u8; 2];
        // SAFETY: caller verified `2 + 2 * listed <= len`.
        unsafe { ptr::copy_nonoverlapping(p.add(2 + 2 * i), rb.as_mut_ptr(), 2) };
        let row = u16::from_ne_bytes(rb) as i32;
        if row >= nrows || row <= prev {
            return Err(corrupt_err(format!(
                "sift: a list of rows is not ascending inside its {nrows} rows"
            )));
        }
        prev = row;
    }
    Ok(())
}

fn blob_len(p: *const c_char, avail: u32, what: &str) -> Result<u32, SiftError> {
    if avail < 4 {
        return Err(corrupt_err(format!(
            "sift: {what} of 0 bytes does not fit its chunk of {avail}"
        )));
    }
    let mut lb = [0u8; 4];
    // SAFETY: `avail >= 4`.
    unsafe { ptr::copy_nonoverlapping(p.cast::<u8>(), lb.as_mut_ptr(), 4) };
    let len = u32::from_le_bytes(lb);
    if !range_within(8, maxalign_u64(len as u64), avail as u64) {
        return Err(corrupt_err(format!(
            "sift: {what} of {len} bytes does not fit its chunk of {avail}"
        )));
    }
    Ok(len)
}

pub(crate) fn cc_blob_ints_impl(
    p: *const c_char,
    avail: u32,
    nvals: u32,
    k0: c_int,
    k1: c_int,
    out: *mut i64,
) -> Result<(), SiftError> {
    let len = blob_len(p, avail, "a codec blob")?;
    let mut rs: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    crate::guard::host_try(|eb| {
        // SAFETY: `p + 8` has `len` bytes verified by `blob_len`.
        unsafe {
            sift_rs_cc_open(
                p.cast::<u8>().add(8),
                len as usize,
                false,
                true,
                nvals,
                &mut rs,
                eb,
            )
        }
    })?;
    let m = k1 - k0;
    let res = if m == nvals as c_int {
        let cap = (nvals as usize) + SIFT_COL_PAD / 8 + 8;
        match scope_alloc_t::<i64>(cap, false) {
            Ok(all) => {
                // SAFETY: `rs` is a valid opened `SiftCc` handle and `all` has `cap` slots.
                let st2 = unsafe { sift_rs_cc_decode(rs, all, &mut eb) };
                if st2 == SiftStatus::Ok && m > 0 {
                    // SAFETY: `out` has `m` writable `i64` slots.
                    unsafe { ptr::copy_nonoverlapping(all, out, m as usize) };
                }
                // SAFETY: `all` was allocated by `scope_alloc_t`.
                unsafe { scope_free(all.cast()) };
                if st2 != SiftStatus::Ok {
                    Err(err_from_buf(st2, &eb))
                } else {
                    Ok(())
                }
            }
            Err(e) => Err(e),
        }
    } else {
        // SAFETY: `rs` is valid and `out` has `m` slots.
        let st2 = unsafe { sift_rs_cc_decode_range(rs, k0 as u32, m as u32, out, &mut eb) };
        if st2 != SiftStatus::Ok {
            Err(err_from_buf(st2, &eb))
        } else {
            Ok(())
        }
    };
    // SAFETY: `rs` was created by `sift_rs_cc_open`.
    unsafe { sift_rs_cc_drop(rs) };
    res
}

fn exc_unpack(stored: &CExcHeader, nrows: c_int) -> Result<*const CExcHeader, SiftError> {
    let cap = nrows as usize + SIFT_COL_PAD / 8 + 8;
    let tags = scope_alloc_t::<i64>(cap, false)?;
    // SAFETY: `stored + 1` points to the packed kinds blob of `payload_bytes`.
    let blob = unsafe { (stored as *const CExcHeader).add(1).cast::<c_char>() };
    let res = cc_blob_ints_impl(blob, stored.payload_bytes, nrows as u32, 0, nrows, tags);
    if let Err(e) = res {
        // SAFETY: `tags` was allocated by `scope_alloc_t`.
        unsafe { scope_free(tags.cast()) };
        return Err(e);
    }
    let mut n: u32 = 0;
    for i in 0..nrows as usize {
        // SAFETY: `i < nrows < cap`.
        let t = unsafe { *tags.add(i) };
        if !(0..=255).contains(&t) {
            // SAFETY: `tags` was allocated by `scope_alloc_t`.
            unsafe { scope_free(tags.cast()) };
            return Err(corrupt_err(format!("sift: the kind of a row is {t}")));
        }
        if t != 0 {
            n += 1;
        }
    }
    if n != stored.n_entries as u32 {
        // SAFETY: `tags` was allocated by `scope_alloc_t`.
        unsafe { scope_free(tags.cast()) };
        return Err(corrupt_err(format!(
            "sift: a chunk lists {n} kinds for {} exceptions",
            stored.n_entries
        )));
    }
    let masked = n > SIFT_EXC_SPARSE_MAX;
    let len = core::mem::size_of::<CExcHeader>()
        + if masked { SIFT_EXC_MASK_WORDS * 8 } else { 0 }
        + (n as usize + 1) * core::mem::size_of::<CVariantExcEntry>();
    let h = match scope_alloc(len, true) {
        Ok(p) => p.cast::<CExcHeader>(),
        Err(e) => {
            // SAFETY: `tags` was allocated by `scope_alloc_t`.
            unsafe { scope_free(tags.cast()) };
            return Err(e);
        }
    };
    // SAFETY: `h` is zero-allocated with `len` bytes.
    unsafe {
        (*h).n_entries = n as u16;
        (*h).flags = if masked { SIFT_EXC_MASKED } else { 0 };
        let mask_ptr = if masked {
            h.add(1).cast::<u64>()
        } else {
            ptr::null_mut()
        };
        let e_ptr = h
            .cast::<u8>()
            .add(core::mem::size_of::<CExcHeader>() + exc_mask_bytes((*h).flags))
            .cast::<CVariantExcEntry>();
        let mut k = 0usize;
        for i in 0..nrows as usize {
            let tv = *tags.add(i) as u8;
            if tv != 0 {
                *e_ptr.add(k) = CVariantExcEntry {
                    row_idx: i as u16,
                    kind: exc_kind(tv),
                    reserved: tv,
                    payload_off: 0,
                };
                k += 1;
                if !mask_ptr.is_null() {
                    *mask_ptr.add(i >> 6) |= 1u64 << (i & 63);
                }
            }
        }
        scope_free(tags.cast());
    }
    Ok(h.cast_const())
}

fn exc_check(h: &CExcHeader, nrows: c_int) -> Result<(), SiftError> {
    let base = (h as *const CExcHeader).cast::<u8>();
    // SAFETY: caller verified `exc_block_len(h)` fits within the chunk.
    let entries = unsafe {
        base.add(core::mem::size_of::<CExcHeader>() + exc_mask_bytes(h.flags))
            .cast::<CVariantExcEntry>()
    };
    let n = h.n_entries as usize;
    for i in 0..n {
        // SAFETY: `i + 1 <= n` and `n + 1` entries exist.
        let ei = unsafe { *entries.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let enext = unsafe { *entries.add(i + 1) };
        let bad_prev = if i > 0 {
            // SAFETY: `i - 1 < n`.
            ei.row_idx <= unsafe { (*entries.add(i - 1)).row_idx }
        } else {
            false
        };
        if (ei.row_idx as c_int) >= nrows || bad_prev || enext.payload_off < ei.payload_off {
            return Err(corrupt_err(format!(
                "sift: exception {i} of a chunk of {nrows} rows is out of order or past its rows"
            )));
        }
    }
    // SAFETY: sentinel entry at index `n` exists.
    let end_off = unsafe { (*entries.add(n)).payload_off };
    if end_off > h.payload_bytes {
        return Err(corrupt_err(format!(
            "sift: the payloads of the exceptions of a chunk do not fit their {} bytes",
            h.payload_bytes
        )));
    }
    if (h.flags & SIFT_EXC_MASKED) != 0 {
        // SAFETY: mask immediately follows `CExcHeader`.
        let mask = unsafe { base.add(core::mem::size_of::<CExcHeader>()).cast::<u64>() };
        let start_w = (nrows / 64) as usize;
        for w in start_w..SIFT_EXC_MASK_WORDS {
            let mut word = 0u64;
            // SAFETY: `w < SIFT_EXC_MASK_WORDS`.
            unsafe {
                ptr::copy_nonoverlapping(
                    mask.add(w).cast::<u8>(),
                    (&mut word as *mut u64).cast::<u8>(),
                    8,
                );
            }
            let forbidden = if w == start_w {
                !((1u64 << (nrows & 63)) - 1)
            } else {
                !0u64
            };
            if (word & forbidden) != 0 {
                return Err(corrupt_err(format!(
                    "sift: the mask of the exceptions of a chunk of {nrows} rows names a row past them"
                )));
            }
        }
    }
    Ok(())
}

fn group_total(v: &CGranuleView, col: c_int) -> Result<c_int, SiftError> {
    let _rf = chunks::checked_non_elem_chunk_ref(
        v,
        col,
        &format!("sift: a chunk of elements names column {col}, which is not in the granule"),
        &format!("sift: the chunk of lengths of column {col} holds elements itself"),
    )?;
    let mut g = chunk_zeroed();
    chunk_open_impl(v, col + 1, &mut g)?;
    let mut total: c_int = 0;
    let res = if g.enc == SIFT_CENC_LIST_LEN {
        match body_holds(&g, 8) {
            Ok(()) => {
                let mut b = [0u8; 4];
                // SAFETY: `g.body` has at least 8 bytes.
                unsafe { ptr::copy_nonoverlapping(g.body.cast::<u8>().add(4), b.as_mut_ptr(), 4) };
                total = u32::from_ne_bytes(b).min(SIFT_GRANULE_ROWS as u32 + 1) as c_int;
                Ok(())
            }
            Err(e) => Err(e),
        }
    } else {
        Ok(())
    };
    chunk_close_impl(&mut g);
    res?;
    if total > SIFT_GRANULE_ROWS as c_int {
        return Err(corrupt_err(format!(
            "sift: the arrays of column {col} hold more elements than a granule"
        )));
    }
    Ok(total)
}

pub(crate) fn chunk_open_impl(
    v: &CGranuleView,
    idx: c_int,
    c: &mut CChunk,
) -> Result<(), SiftError> {
    // SAFETY: `v.hdr` is valid and `idx < hdr.nchunks`.
    let hdr = unsafe { &*v.hdr };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rf = unsafe { &*view_hdr_chunks(v).add(idx as usize) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut p = unsafe { chunk_ptr_checked(v, idx)? };
    let mut len = rf.len;

    let nrows = if (rf.flags & SIFT_CHUNK_ELEMS) != 0 {
        group_total(v, (rf.flags >> SIFT_CHUNK_GROUP_SHIFT) as c_int)?
    } else {
        hdr.nrows as c_int
    };
    *c = chunk_zeroed();
    c.ref_ = rf as *const CChunkRef;
    c.view = v as *const CGranuleView;
    c.idx = idx;
    c.enc = rf.enc & SIFT_ENC_MASK;
    c.nrows = nrows;
    c.nnonnull = rf.nnonnull as c_int;

    let res: Result<(), SiftError> = (|| {
        if (rf.flags & SIFT_CHUNK_COMPRESSED) != 0 {
            if rf.len < 8 {
                return Err(corrupt_err(
                    "sift: a wrapped chunk is shorter than its header",
                ));
            }
            let mut hb = [0u8; 8];
            // SAFETY: `rf.len >= 8`.
            unsafe { ptr::copy_nonoverlapping(p.cast::<u8>(), hb.as_mut_ptr(), 8) };
            let alg = u32::from_ne_bytes([hb[0], hb[1], hb[2], hb[3]]);
            let raw_len = u32::from_ne_bytes([hb[4], hb[5], hb[6], hb[7]]);
            if raw_len > SIFT_CHUNK_RAW_MAX {
                return Err(corrupt_err(format!(
                    "sift: a wrapped chunk claims {raw_len} bytes"
                )));
            }
            // SAFETY: `sift_host_colz_available` never longjmps.
            if !unsafe { crate::c_host::sift_host_colz_available(alg as u8) } {
                return Err(unsupported_err(
                    format!("sift: chunk compression {alg} is not available in this build"),
                    "Install a pg_sift built with the library, or REINDEX with this version.",
                ));
            }
            let raw = scope_alloc(raw_len as usize + 8, false)?.cast::<c_char>();
            chunk_set_raw(c, raw);
            c.owned |= SIFT_CHUNK_OWN_RAW;
            // SAFETY: `p + 8` has `rf.len - 8` bytes and `raw` has `raw_len + 8` bytes.
            let ok = unsafe {
                sift_colz_decompress(
                    alg as c_int,
                    p.add(8).cast(),
                    (rf.len - 8) as usize,
                    raw.cast(),
                    raw_len as usize,
                )
            };
            if !ok {
                return Err(corrupt_err(
                    "sift: a wrapped chunk does not decompress to its length",
                ));
            }
            p = raw.cast_const();
            len = raw_len;
        }
        chunk_set_raw(c, p);
        let mut off: usize = 0;

        if (rf.flags & (SIFT_CHUNK_ALL_VALID | SIFT_CHUNK_ALL_NULL)) == 0 {
            if (rf.enc & (SIFT_ENC_NULL_SPARSE | SIFT_ENC_NONNULL_SPARSE)) != 0 {
                let nulls = (rf.enc & SIFT_ENC_NULL_SPARSE) != 0;
                let bm_bytes = ((c.nrows + 7) / 8) as usize + 8;
                let bm = scope_alloc(bm_bytes, false)?.cast::<u8>();
                c.validity = bm.cast_const();
                c.owned |= SIFT_CHUNK_OWN_VALID;
                if len < 2 {
                    return Err(corrupt_err(
                        "sift: a list of rows is shorter than its count",
                    ));
                }
                let mut lb = [0u8; 2];
                // SAFETY: `len >= 2`.
                unsafe { ptr::copy_nonoverlapping(p.cast::<u8>(), lb.as_mut_ptr(), 2) };
                let listed = u16::from_ne_bytes(lb) as u32;
                if listed > c.nrows as u32 || 2 + 2 * listed > len {
                    return Err(corrupt_err(format!(
                        "sift: a list of {listed} rows does not fit its chunk"
                    )));
                }
                check_row_list(rf, p.cast::<u8>(), c.nrows)?;
                // SAFETY: `bm` has `bm_bytes` bytes.
                unsafe { ptr::write_bytes(bm, if nulls { 0xFF } else { 0 }, bm_bytes) };
                for i in 0..listed as usize {
                    let mut rb = [0u8; 2];
                    // SAFETY: `2 + 2 * listed <= len`.
                    unsafe {
                        ptr::copy_nonoverlapping(p.cast::<u8>().add(2 + 2 * i), rb.as_mut_ptr(), 2);
                    }
                    let row = u16::from_ne_bytes(rb) as usize;
                    // SAFETY: `row < c.nrows` verified by `check_row_list`.
                    unsafe {
                        let byte = bm.add(row >> 3);
                        if nulls {
                            *byte &= !(1u8 << (row & 7));
                        } else {
                            *byte |= 1u8 << (row & 7);
                        }
                    }
                }
                let step = maxalign(2 + 2 * listed as usize);
                if step > len as usize - off {
                    return Err(corrupt_err(
                        "sift: the listed rows of a chunk do not fit it",
                    ));
                }
                off += step;
            } else {
                let step = maxalign(((c.nrows + 7) / 8) as usize);
                if step > len as usize - off {
                    return Err(corrupt_err(format!(
                        "sift: the validity of a chunk is shorter than its {} rows",
                        c.nrows
                    )));
                }
                // SAFETY: `off + step <= len`.
                c.validity = unsafe { p.add(off).cast::<u8>() };
                off += step;
            }
        }

        if (rf.flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) != 0 {
            if off + core::mem::size_of::<CExcHeader>() > len as usize {
                return Err(corrupt_err("sift: a chunk ends before its exceptions"));
            }
            // SAFETY: `off + sizeof(CExcHeader) <= len`.
            let stored = unsafe { &*p.add(off).cast::<CExcHeader>() };
            if (stored.n_entries as usize) > SIFT_GRANULE_ROWS
                || c.nrows > SIFT_GRANULE_ROWS as c_int
            {
                return Err(corrupt_err(format!(
                    "sift: a chunk has {} exceptions",
                    stored.n_entries
                )));
            }
            let elen = exc_block_len(stored);
            if !range_within(off as u64, elen, len as u64) {
                return Err(corrupt_err("sift: the exceptions of a chunk do not fit it"));
            }
            chunk_set_exc_len(c, elen as u32);
            if (stored.flags & SIFT_EXC_KINDS_PACKED) != 0 {
                c.exc = exc_unpack(stored, c.nrows)?;
                c.owned |= SIFT_CHUNK_OWN_EXC;
            } else {
                exc_check(stored, c.nrows)?;
                c.exc = stored as *const CExcHeader;
            }
            off += chunk_exc_len(c) as usize;
        }

        if (rf.enc & SIFT_ENC_KEY_HAS_MASK) != 0 {
            if off + core::mem::size_of::<CKeyPresentHdr>() > len as usize {
                return Err(corrupt_err(
                    "sift: the rows of a key end the chunk before their header",
                ));
            }
            // SAFETY: `off + sizeof(CKeyPresentHdr) <= len`.
            let kh = unsafe { &*p.add(off).cast::<CKeyPresentHdr>() };
            let bytes = if kh.mode == SIFT_KP_BITMAP {
                maxalign(((c.nrows + 7) / 8) as usize)
            } else {
                maxalign(2 * kh.count as usize)
            };
            if (kh.mode != SIFT_KP_ARRAY16
                && kh.mode != SIFT_KP_NEG_ARRAY16
                && kh.mode != SIFT_KP_BITMAP)
                || (kh.count as c_int) > c.nrows
                || (kh.npresent as c_int) > c.nrows
                || (kh.mode == SIFT_KP_BITMAP && (kh.count as c_int) != c.nrows)
                || off + core::mem::size_of::<CKeyPresentHdr>() + bytes > len as usize
            {
                return Err(corrupt_err(format!(
                    "sift: the rows of a key (mode {}, {} of them) do not fit the chunk of {} rows",
                    kh.mode, kh.count, c.nrows
                )));
            }
            key_present_check_impl(kh, c.nrows)?;
            chunk_set_keyp(c, kh);
            off += core::mem::size_of::<CKeyPresentHdr>() + bytes;
        }

        if off > len as usize {
            return Err(corrupt_err(format!(
                "sift: the validity, exceptions and rows of a key of a chunk do not fit its {len} bytes"
            )));
        }
        // SAFETY: `off <= len`.
        c.body = unsafe { p.add(off) };
        c.body_len = len - off as u32;
        if c.enc == SIFT_CENC_ALL_NULL && c.nnonnull != 0 {
            return Err(corrupt_err(format!(
                "sift: a chunk encoded as all NULL says {} of its {} rows hold a value",
                c.nnonnull, c.nrows
            )));
        }
        let expected_nn = if (rf.flags & SIFT_CHUNK_ALL_NULL) != 0 {
            0
        } else if c.validity.is_null() {
            c.nrows
        } else {
            chunk_rank_impl(c, c.nrows)
        };
        if c.nnonnull != expected_nn {
            return Err(corrupt_err(format!(
                "sift: a chunk of {} rows says {} hold a value, its validity another count",
                c.nrows, c.nnonnull
            )));
        }
        Ok(())
    })();

    if let Err(e) = res {
        chunk_close_impl(c);
        return Err(e);
    }
    Ok(())
}
